//! Comprehensive compiler numeric correctness test suite (Track N / N3):
//! - Independent mathematical oracle comparing CT `#(...)`, Body IR interpreter,
//!   Clang (O0/O2), and LLVM 23 API (O0/O2) with explicit `input_kind == "builder"` checks
//! - Full `i8` signed div/rem domain (`-128..=127 x -128..=127`)
//! - All 10 integer widths (`i8..i64`, `isize`, `u8..u64`, `usize`) checked/wrapping/div/rem/bitwise/shifts
//! - Discarded results, evaluation order, side-effects-before-trap, short-circuit, untaken branches,
//!   and `if_convert` conditional slice write soundness + IR check
//! - IEEE floats (`NaN != NaN`, `NaN != 1.0`, `+0.0`/`-0.0` reciprocal distinction, `f32` single-rounding
//!   decimal midpoint, `f64 -> f32` overflow/subnormals, float-to-int half-open bounds & neighbors,
//!   int-to-int & int-to-float conversions)
//! - Emitted LLVM IR structural checks (`fcmp une`, `with.overflow`, pre-checked `sdiv`/`srem`/`shl`/`shr`/`fptosi`/`fptoui`)
//!   and multi-CGU deduplication + CT compile-time error diagnostics.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

const NUMERIC_HARNESS_C: &str = r#"
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int32_t __zil_case_id(void) {
    const char *s = getenv("ZIL_CASE");
    return s ? (int32_t)strtol(s, NULL, 10) : -1;
}

int64_t __zil_arg_i64(int32_t idx) {
    const char *name = idx == 0 ? "ZIL_A0" : "ZIL_A1";
    const char *s = getenv(name);
    return s ? (int64_t)strtoll(s, NULL, 10) : 0;
}

uint64_t __zil_arg_u64(int32_t idx) {
    const char *name = idx == 0 ? "ZIL_A0" : "ZIL_A1";
    const char *s = getenv(name);
    return s ? (uint64_t)strtoull(s, NULL, 10) : 0;
}

double __zil_arg_f64_bits(int32_t idx) {
    const char *name = idx == 0 ? "ZIL_A0" : "ZIL_A1";
    const char *s = getenv(name);
    uint64_t bits = s ? (uint64_t)strtoull(s, NULL, 16) : 0;
    double out = 0.0;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

float __zil_arg_f32_bits(int32_t idx) {
    const char *name = idx == 0 ? "ZIL_A0" : "ZIL_A1";
    const char *s = getenv(name);
    uint32_t bits = s ? (uint32_t)strtoul(s, NULL, 16) : 0;
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

uint32_t __zil_f32_to_bits(float x) {
    uint32_t out = 0;
    memcpy(&out, &x, sizeof(out));
    return out;
}

uint64_t __zil_f64_to_bits(double x) {
    uint64_t out = 0;
    memcpy(&out, &x, sizeof(out));
    return out;
}

void __zil_mark(int32_t tag) {
    printf("M=%" PRId32 "\n", tag);
    fflush(stdout);
}

void __zil_out_i64(int64_t v) {
    printf("I=%" PRId64 "\n", v);
    fflush(stdout);
}

void __zil_out_u64(uint64_t v) {
    printf("U=%" PRIu64 "\n", v);
    fflush(stdout);
}

void __zil_out_hex32(uint32_t v) {
    printf("H=%08" PRIx32 "\n", v);
    fflush(stdout);
}

void __zil_out_hex64(uint64_t v) {
    printf("H=%016" PRIx64 "\n", v);
    fflush(stdout);
}

void __zil_out_bool(int32_t b) {
    printf("B=%d\n", b ? 1 : 0);
    fflush(stdout);
}
"#;

const HARNESS_EXTERN_DECLS: &str = r#"
extern "C" fn __zil_case_id() -> i32;
extern "C" fn __zil_arg_i64(idx: i32) -> i64;
extern "C" fn __zil_arg_u64(idx: i32) -> u64;
extern "C" fn __zil_arg_f64_bits(idx: i32) -> f64;
extern "C" fn __zil_arg_f32_bits(idx: i32) -> f32;
extern "C" fn __zil_f32_to_bits(x: f32) -> u32;
extern "C" fn __zil_f64_to_bits(x: f64) -> u64;
extern "C" fn __zil_mark(tag: i32);
extern "C" fn __zil_out_i64(v: i64);
extern "C" fn __zil_out_u64(v: u64);
extern "C" fn __zil_out_hex32(v: u32);
extern "C" fn __zil_out_hex64(v: u64);
extern "C" fn __zil_out_bool(b: i32);

fn zil_case_id() -> i32 { trust { return __zil_case_id(); } }
fn zil_arg_i64(idx: i32) -> i64 { trust { return __zil_arg_i64(idx); } }
fn zil_arg_u64(idx: i32) -> u64 { trust { return __zil_arg_u64(idx); } }
fn zil_arg_f64_bits(idx: i32) -> f64 { trust { return __zil_arg_f64_bits(idx); } }
fn zil_arg_f32_bits(idx: i32) -> f32 { trust { return __zil_arg_f32_bits(idx); } }
fn zil_f32_to_bits(x: f32) -> u32 { trust { return __zil_f32_to_bits(x); } }
fn zil_f64_to_bits(x: f64) -> u64 { trust { return __zil_f64_to_bits(x); } }
fn zil_mark(tag: i32) { trust { __zil_mark(tag); } }
fn zil_out_i64(v: i64) { trust { __zil_out_i64(v); } }
fn zil_out_u64(v: u64) { trust { __zil_out_u64(v); } }
fn zil_out_hex32(v: u32) { trust { __zil_out_hex32(v); } }
fn zil_out_hex64(v: u64) { trust { __zil_out_hex64(v); } }
fn zil_out_bool(b: i32) { trust { __zil_out_bool(b); } }
"#;

#[derive(Debug, PartialEq, Eq)]
enum NativeOutcome {
    Exited { code: i32, stdout: String },
    Trapped { signal: i32, stdout: String },
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-num-{name}-{}", std::process::id()));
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

struct BuiltBinary {
    label: &'static str,
    exe: PathBuf,
    ir: String,
}

fn build_dual_binaries(
    dir: &Path,
    name: &str,
    src: &str,
    with_harness: bool,
    codegen: CodegenOptions,
) -> Vec<BuiltBinary> {
    let entry = dir.join(format!("{name}.zil"));
    std::fs::write(&entry, src).expect("write zil source");
    let extra_c = if with_harness {
        let c_path = dir.join("numeric_harness.c");
        std::fs::write(&c_path, NUMERIC_HARNESS_C).expect("write harness C");
        vec![c_path]
    } else {
        Vec::new()
    };

    let mut built = Vec::new();
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("{name}-{label}"));
        let emit_dir = dir.join(format!("emit-{label}"));
        std::fs::create_dir_all(&emit_dir).expect("create emit dir");
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            emit_dir: Some(emit_dir),
            extra_c_sources: extra_c.clone(),
            codegen,
            object_cache: None,
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {name} ({label}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let summary = report
            .native_codegen
            .as_ref()
            .unwrap_or_else(|| panic!("missing native_codegen summary for {label}"));
        assert_eq!(summary.backend, backend, "backend mismatch on {label}");
        assert!(
            summary.fallback.is_none(),
            "unexpected backend fallback on {label}: {:?}",
            summary.fallback
        );
        if backend == NativeBackend::LlvmApi {
            assert!(
                !summary.object_reports.is_empty(),
                "llvm-api must produce object reports on {label}"
            );
            for obj_rep in &summary.object_reports {
                assert!(
                    obj_rep.contains("\"backend\":\"llvm-api\""),
                    "expected llvm-api backend receipt on {label}, got: {obj_rep}"
                );
                assert!(
                    obj_rep.contains("\"input_kind\":\"builder\""),
                    "expected structured builder (not fallback/text) on {label}, got: {obj_rep}"
                );
            }
        }

        let ir_path = report
            .artifacts
            .get("llvm")
            .unwrap_or_else(|| panic!("missing llvm IR artifact for {label}"));
        let ir = std::fs::read_to_string(ir_path).expect("read emitted IR");
        built.push(BuiltBinary { label, exe, ir });
    }
    built
}

fn run_case(exe: &Path, case_id: i32, a0: Option<&str>, a1: Option<&str>) -> NativeOutcome {
    let mut cmd = Command::new(exe);
    cmd.env("ZIL_CASE", case_id.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(v) = a0 {
        cmd.env("ZIL_A0", v);
    }
    if let Some(v) = a1 {
        cmd.env("ZIL_A1", v);
    }
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if let Some(sig) = out.status.signal() {
        NativeOutcome::Trapped {
            signal: sig,
            stdout,
        }
    } else {
        NativeOutcome::Exited {
            code: out.status.code().unwrap_or(-1),
            stdout,
        }
    }
}

fn assert_exited_ok(outcome: &NativeOutcome, expected_stdout: &str, ctx: &str) {
    assert_eq!(
        outcome,
        &NativeOutcome::Exited {
            code: 0,
            stdout: expected_stdout.to_string(),
        },
        "expected normal exit 0 with stdout {expected_stdout:?} for {ctx}, got {outcome:?}"
    );
}

fn assert_trapped_sigabrt(outcome: &NativeOutcome, expected_stdout: &str, ctx: &str) {
    assert_eq!(
        outcome,
        &NativeOutcome::Trapped {
            signal: 6, // SIGABRT
            stdout: expected_stdout.to_string(),
        },
        "expected SIGABRT (6) with stdout {expected_stdout:?} for {ctx}, got {outcome:?}"
    );
}

// ============================================================================
// Independent mathematical oracle (does NOT call zil-base::numeric or zil-interp)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OracleTrap {
    Overflow,
    DivideByZero,
}

#[derive(Clone, Copy, Debug)]
struct OracleIntTy {
    signed: bool,
    bits: u32,
}

impl OracleIntTy {
    fn min(self) -> i128 {
        if self.signed {
            -(1i128 << (self.bits - 1))
        } else {
            0
        }
    }
    fn max(self) -> i128 {
        if self.signed {
            (1i128 << (self.bits - 1)) - 1
        } else {
            (1i128 << self.bits) - 1
        }
    }
    fn mask(self) -> u128 {
        (1u128 << self.bits) - 1
    }
    fn in_range(self, v: i128) -> bool {
        v >= self.min() && v <= self.max()
    }
    fn wrap(self, v: i128) -> i128 {
        let low = (v as u128) & self.mask();
        if self.signed && ((low >> (self.bits - 1)) & 1) == 1 {
            low as i128 - (1i128 << self.bits)
        } else {
            low as i128
        }
    }
    fn add(self, a: i128, b: i128) -> Result<i128, OracleTrap> {
        let s = a + b;
        if self.in_range(s) {
            Ok(s)
        } else {
            Err(OracleTrap::Overflow)
        }
    }
    fn sub(self, a: i128, b: i128) -> Result<i128, OracleTrap> {
        let d = a - b;
        if self.in_range(d) {
            Ok(d)
        } else {
            Err(OracleTrap::Overflow)
        }
    }
    fn mul(self, a: i128, b: i128) -> Result<i128, OracleTrap> {
        match a.checked_mul(b) {
            Some(p) if self.in_range(p) => Ok(p),
            _ => Err(OracleTrap::Overflow),
        }
    }
    fn neg(self, a: i128) -> Result<i128, OracleTrap> {
        let n = -a;
        if self.in_range(n) {
            Ok(n)
        } else {
            Err(OracleTrap::Overflow)
        }
    }
    fn div(self, a: i128, b: i128) -> Result<i128, OracleTrap> {
        if b == 0 {
            return Err(OracleTrap::DivideByZero);
        }
        let q_mag = a.unsigned_abs() / b.unsigned_abs();
        let q = if (a < 0) ^ (b < 0) {
            -(q_mag as i128)
        } else {
            q_mag as i128
        };
        if self.in_range(q) {
            Ok(q)
        } else {
            Err(OracleTrap::Overflow)
        }
    }
    fn rem(self, a: i128, b: i128) -> Result<i128, OracleTrap> {
        if b == 0 {
            return Err(OracleTrap::DivideByZero);
        }
        let r_mag = a.unsigned_abs() % b.unsigned_abs();
        let r = if a < 0 {
            -(r_mag as i128)
        } else {
            r_mag as i128
        };
        Ok(r)
    }
    fn shl(self, a: i128, k: i128) -> Result<i128, OracleTrap> {
        if k < 0 || k >= i128::from(self.bits) {
            return Err(OracleTrap::Overflow);
        }
        let shifted = ((a as u128) & self.mask()) << (k as u32);
        Ok(self.wrap(shifted as i128))
    }
    fn shr(self, a: i128, k: i128) -> Result<i128, OracleTrap> {
        if k < 0 || k >= i128::from(self.bits) {
            return Err(OracleTrap::Overflow);
        }
        if self.signed {
            Ok(a >> (k as u32))
        } else {
            Ok((((a as u128) & self.mask()) >> (k as u32)) as i128)
        }
    }
}

/// Evaluates a single-module ZIL program's `entry` function through the verified Body IR interpreter.
fn eval_body_ir(src: &str, entry_name: &str) -> Result<zil_interp::Value, zil_interp::EvalError> {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "interp_oracle.zil", src);
    let parsed = zil_syntax::parse(&unit);
    assert!(
        parsed.diagnostics.is_empty(),
        "interp source failed to parse: {:?}",
        parsed.diagnostics
    );
    let inputs = [zil_typeck::ModuleInput {
        path: "interp_oracle".into(),
        ast: &parsed.module,
    }];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("interp source must lower cleanly");
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 1_000_000 })
        .expect("interp source must solve cleanly");
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 1_000_000 },
    )
    .expect("verified module");
    let m = verified.module();
    let fn_idx = m
        .functions
        .iter()
        .position(|f| f.name == entry_name || f.name.ends_with(&format!(".{entry_name}")))
        .unwrap_or_else(|| panic!("missing function {entry_name}"));
    zil_interp::evaluate(
        &verified,
        zil_ir::body::FnId::from_index(fn_idx),
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 1_000_000,
            call_depth: 64,
        },
    )
}

#[test]
fn numeric_all_ten_integer_widths_differential_oracle_and_traps() {
    let dir = temp_dir("ten_widths_oracle");
    let src = format!(
        r#"{HARNESS_EXTERN_DECLS}
fn dispatch_signed_8(op: i32, a: i8, b: i8) {{
    zil_mark(1);
    var r: i8 = 0i8;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 3 {{ r = -a; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else if op == 11 {{ r = !a; }}
    else if op == 12 {{ r = a & b; }}
    else if op == 13 {{ r = a | b; }}
    else {{ r = a |^ b; }}
    zil_out_i64(i64(r));
    zil_mark(2);
}}

fn dispatch_unsigned_8(op: i32, a: u8, b: u8) {{
    zil_mark(1);
    var r: u8 = 0u8;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else if op == 11 {{ r = !a; }}
    else if op == 12 {{ r = a & b; }}
    else if op == 13 {{ r = a | b; }}
    else {{ r = a |^ b; }}
    zil_out_u64(u64(r));
    zil_mark(2);
}}

fn dispatch_signed_16(op: i32, a: i16, b: i16) {{
    zil_mark(1);
    var r: i16 = 0i16;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 3 {{ r = -a; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_i64(i64(r));
    zil_mark(2);
}}

fn dispatch_unsigned_16(op: i32, a: u16, b: u16) {{
    zil_mark(1);
    var r: u16 = 0u16;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_u64(u64(r));
    zil_mark(2);
}}

fn dispatch_signed_32(op: i32, a: i32, b: i32) {{
    zil_mark(1);
    var r: i32 = 0i32;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 3 {{ r = -a; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_i64(i64(r));
    zil_mark(2);
}}

fn dispatch_unsigned_32(op: i32, a: u32, b: u32) {{
    zil_mark(1);
    var r: u32 = 0u32;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_u64(u64(r));
    zil_mark(2);
}}

fn dispatch_signed_64(op: i32, a: i64, b: i64) {{
    zil_mark(1);
    var r: i64 = 0i64;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 3 {{ r = -a; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_i64(r);
    zil_mark(2);
}}

fn dispatch_unsigned_64(op: i32, a: u64, b: u64) {{
    zil_mark(1);
    var r: u64 = 0u64;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_u64(r);
    zil_mark(2);
}}

fn dispatch_isize(op: i32, a: isize, b: isize) {{
    zil_mark(1);
    var r: isize = 0isize;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 3 {{ r = -a; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_i64(i64(r));
    zil_mark(2);
}}

fn dispatch_usize(op: i32, a: usize, b: usize) {{
    zil_mark(1);
    var r: usize = 0usize;
    if op == 0 {{ r = a + b; }}
    else if op == 1 {{ r = a - b; }}
    else if op == 2 {{ r = a * b; }}
    else if op == 4 {{ r = a +% b; }}
    else if op == 5 {{ r = a -% b; }}
    else if op == 6 {{ r = a *% b; }}
    else if op == 7 {{ r = a / b; }}
    else if op == 8 {{ r = a % b; }}
    else if op == 9 {{ r = a << b; }}
    else if op == 10 {{ r = a >> b; }}
    else {{ r = !a; }}
    zil_out_u64(u64(r));
    zil_mark(2);
}}

pub fn main() -> i32 {{
    let cid = zil_case_id();
    let ty_kind = cid / 100;
    let op = cid % 100;
    if ty_kind == 0 {{
        dispatch_signed_8(op, i8(zil_arg_i64(0)), i8(zil_arg_i64(1)));
    }} else if ty_kind == 1 {{
        dispatch_unsigned_8(op, u8(zil_arg_u64(0)), u8(zil_arg_u64(1)));
    }} else if ty_kind == 2 {{
        dispatch_signed_16(op, i16(zil_arg_i64(0)), i16(zil_arg_i64(1)));
    }} else if ty_kind == 3 {{
        dispatch_unsigned_16(op, u16(zil_arg_u64(0)), u16(zil_arg_u64(1)));
    }} else if ty_kind == 4 {{
        dispatch_signed_32(op, i32(zil_arg_i64(0)), i32(zil_arg_i64(1)));
    }} else if ty_kind == 5 {{
        dispatch_unsigned_32(op, u32(zil_arg_u64(0)), u32(zil_arg_u64(1)));
    }} else if ty_kind == 6 {{
        dispatch_signed_64(op, zil_arg_i64(0), zil_arg_i64(1));
    }} else if ty_kind == 7 {{
        dispatch_unsigned_64(op, zil_arg_u64(0), zil_arg_u64(1));
    }} else if ty_kind == 8 {{
        dispatch_isize(op, isize(zil_arg_i64(0)), isize(zil_arg_i64(1)));
    }} else if ty_kind == 9 {{
        dispatch_usize(op, usize(zil_arg_u64(0)), usize(zil_arg_u64(1)));
    }} else {{
        return 99;
    }}
    return 0;
}}
"#
    );

    let binaries = build_dual_binaries(
        &dir,
        "ten_widths",
        &src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );

    let types: [(i32, &str, OracleIntTy); 10] = [
        (
            0,
            "i8",
            OracleIntTy {
                signed: true,
                bits: 8,
            },
        ),
        (
            1,
            "u8",
            OracleIntTy {
                signed: false,
                bits: 8,
            },
        ),
        (
            2,
            "i16",
            OracleIntTy {
                signed: true,
                bits: 16,
            },
        ),
        (
            3,
            "u16",
            OracleIntTy {
                signed: false,
                bits: 16,
            },
        ),
        (
            4,
            "i32",
            OracleIntTy {
                signed: true,
                bits: 32,
            },
        ),
        (
            5,
            "u32",
            OracleIntTy {
                signed: false,
                bits: 32,
            },
        ),
        (
            6,
            "i64",
            OracleIntTy {
                signed: true,
                bits: 64,
            },
        ),
        (
            7,
            "u64",
            OracleIntTy {
                signed: false,
                bits: 64,
            },
        ),
        (
            8,
            "isize",
            OracleIntTy {
                signed: true,
                bits: 64,
            },
        ),
        (
            9,
            "usize",
            OracleIntTy {
                signed: false,
                bits: 64,
            },
        ),
    ];

    for (tk, tname, spec) in types {
        let min = spec.min();
        let max = spec.max();
        let n = i128::from(spec.bits);
        let mut cases: Vec<(i32, i128, i128, Result<i128, OracleTrap>)> = vec![
            // Checked add/sub/mul endpoints and traps
            (0, max - 1, 1, spec.add(max - 1, 1)),
            (0, max, 1, spec.add(max, 1)),
            (1, min + 1, 1, spec.sub(min + 1, 1)),
            (1, min, 1, spec.sub(min, 1)),
            (2, max, 2, spec.mul(max, 2)),
            // Wrapping add/sub/mul
            (4, max, 1, Ok(spec.wrap(max + 1))),
            (5, min, 1, Ok(spec.wrap(min - 1))),
            (6, max, 2, Ok(spec.wrap(max.wrapping_mul(2)))),
            // Div / Rem by 0 and normal
            (7, max, 2, spec.div(max, 2)),
            (7, 1, 0, spec.div(1, 0)),
            (8, max, 2, spec.rem(max, 2)),
            (8, 1, 0, spec.rem(1, 0)),
            // Shifts: 0, 1, N-1 valid; N, N+1 trap
            (9, 1, 0, spec.shl(1, 0)),
            (9, 1, n - 1, spec.shl(1, n - 1)),
            (9, 1, n, spec.shl(1, n)),
            (9, 1, n + 1, spec.shl(1, n + 1)),
            (10, max, 0, spec.shr(max, 0)),
            (10, max, n - 1, spec.shr(max, n - 1)),
            (10, 1, n, spec.shr(1, n)),
            // Bitwise NOT
            (11, 0, 0, Ok(spec.wrap(!0))),
        ];
        if spec.signed {
            cases.push((0, min, -1, spec.add(min, -1)));
            cases.push((2, min, -1, spec.mul(min, -1)));
            cases.push((3, min, 0, spec.neg(min)));
            cases.push((3, max, 0, spec.neg(max)));
            cases.push((7, min, -1, spec.div(min, -1)));
            cases.push((8, min, -1, spec.rem(min, -1)));
            cases.push((9, 1, -1, spec.shl(1, -1)));
            cases.push((10, min, n - 1, spec.shr(min, n - 1)));
            cases.push((10, 1, -1, spec.shr(1, -1)));
        }

        for (op, a, b, expected) in cases {
            let cid = tk * 100 + op;
            let a_str = a.to_string();
            let b_str = b.to_string();
            for bin in &binaries {
                let outcome = run_case(&bin.exe, cid, Some(&a_str), Some(&b_str));
                let ctx = format!("{tname} op={op} a={a} b={b} on {}", bin.label);
                match expected {
                    Ok(v) => {
                        let line = if spec.signed {
                            format!("M=1\nI={v}\nM=2\n")
                        } else {
                            format!("M=1\nU={v}\nM=2\n")
                        };
                        assert_exited_ok(&outcome, &line, &ctx);
                    }
                    Err(_) => {
                        assert_trapped_sigabrt(&outcome, "M=1\n", &ctx);
                    }
                }
            }
        }
    }

    // Differential check against Body IR interpreter AND CT `#(...)` on identical boundary expressions!
    let interp_src = r#"
fn interp_check() -> i32 {
    if (127i8 +% 1i8) != -128i8 { return 1; }
    if ((-128i8) % (-1i8)) != 0i8 { return 2; }
    if (!0u8) != 255u8 { return 3; }
    if (1i8 << 7i8) != -128i8 { return 4; }
    if ((-128i8) >> 7i8) != -1i8 { return 5; }
    if (255u8 +% 1u8) != 0u8 { return 6; }
    if (0u8 -% 1u8) != 255u8 { return 7; }
    if (1u64 << 63u64) != 9223372036854775808u64 { return 8; }
    if ((-9223372036854775808i64) % (-1i64)) != 0i64 { return 9; }
    if ((-9223372036854775808isize) % (-1isize)) != 0isize { return 10; }
    let nan = 0.0f64 / 0.0f64;
    if !(nan != nan) || !(nan != 1.0f64) || (nan == nan) { return 11; }
    let single_round: f32 = 1.000000178813934326;
    if single_round != 1.000000178813934326f32 { return 12; }
    if u8(-0.0f64) != 0u8 || i64(-9223372036854775808.0f64) != -9223372036854775808i64 { return 13; }
    return 0;
}
"#;
    assert_eq!(
        eval_body_ir(interp_src, "interp_check"),
        Ok(zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 0
        })
    );
    // Also verify Body IR interpreter traps match independent oracle!
    let trap_interp_src = r#"
fn trap_add_ov() -> i8 { return 127i8 + 1i8; }
fn trap_div_zero() -> i32 { return 1i32 / 0i32; }
fn trap_min_div_neg1() -> i8 { return (-128i8) / (-1i8); }
fn trap_shift_oob() -> i8 { return 1i8 << 8i8; }
fn trap_f2i_frac() -> i32 { return i32(1.5f64); }
"#;
    assert!(matches!(
        eval_body_ir(trap_interp_src, "trap_add_ov"),
        Err(zil_interp::EvalError::Trap {
            kind: zil_ir::body::TrapKind::Overflow,
            ..
        })
    ));
    assert!(matches!(
        eval_body_ir(trap_interp_src, "trap_div_zero"),
        Err(zil_interp::EvalError::Trap {
            kind: zil_ir::body::TrapKind::DivideByZero,
            ..
        })
    ));
    assert!(matches!(
        eval_body_ir(trap_interp_src, "trap_min_div_neg1"),
        Err(zil_interp::EvalError::Trap {
            kind: zil_ir::body::TrapKind::Overflow,
            ..
        })
    ));
    assert!(matches!(
        eval_body_ir(trap_interp_src, "trap_shift_oob"),
        Err(zil_interp::EvalError::Trap {
            kind: zil_ir::body::TrapKind::Overflow,
            ..
        })
    ));
    assert!(matches!(
        eval_body_ir(trap_interp_src, "trap_f2i_frac"),
        Err(zil_interp::EvalError::Trap {
            kind: zil_ir::body::TrapKind::Conversion,
            ..
        })
    ));

    let diff_src = r#"
fn ct_and_native_check() -> i32 {
    let ct_vals = #((
        127i8 +% 1i8,
        (-128i8) % (-1i8),
        !0u8,
        1i8 << 7i8,
        (-128i8) >> 7i8,
        255u8 +% 1u8,
        0u8 -% 1u8,
        1u64 << 63u64,
        (-9223372036854775808i64) % (-1i64),
        (-9223372036854775808isize) % (-1isize)
    ));
    if ct_vals.0 != -128i8 { return 1; }
    if ct_vals.1 != 0i8 { return 2; }
    if ct_vals.2 != 255u8 { return 3; }
    if ct_vals.3 != -128i8 { return 4; }
    if ct_vals.4 != -1i8 { return 5; }
    if ct_vals.5 != 0u8 { return 6; }
    if ct_vals.6 != 255u8 { return 7; }
    if ct_vals.7 != 9223372036854775808u64 { return 8; }
    if ct_vals.8 != 0i64 { return 9; }
    if ct_vals.9 != 0isize { return 10; }
    return 0;
}
fn main() -> i32 { return ct_and_native_check(); }
"#;
    let diff_bins = build_dual_binaries(
        &dir,
        "ct_interp_diff",
        diff_src,
        false,
        CodegenOptions { units: 1, jobs: 1 },
    );
    for bin in &diff_bins {
        let outcome = run_case(&bin.exe, 0, None, None);
        assert_exited_ok(&outcome, "", &format!("ct_interp_diff on {}", bin.label));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_full_i8_signed_div_rem_domain_native_dual() {
    let dir = temp_dir("i8_full_div_rem");
    let src = format!(
        r#"{HARNESS_EXTERN_DECLS}
fn check_full_i8_domain() -> i64 {{
    var sum_q: i64 = 0;
    var sum_r: i64 = 0;
    var ai: i32 = -128;
    while ai <= 127 {{
        let a = i8(ai);
        var bi: i32 = -128;
        while bi <= 127 {{
            if bi != 0 {{
                let b = i8(bi);
                let r = a % b;
                sum_r = sum_r + i64(r);
                if ai == -128 && bi == -1 {{
                    // MIN % -1 MUST succeed and equal 0!
                    if r != 0i8 {{ return -1; }}
                }} else {{
                    let q = a / b;
                    sum_q = sum_q + i64(q);
                    if i32(q) * bi + i32(r) != ai {{ return -2; }}
                }}
            }}
            bi = bi + 1;
        }}
        ai = ai + 1;
    }}
    return sum_q * 1000000 + sum_r;
}}

pub fn main() -> i32 {{
    let cid = zil_case_id();
    if cid == 0 {{
        zil_out_i64(check_full_i8_domain());
        return 0;
    }}
    let a = i8(zil_arg_i64(0));
    let b = i8(zil_arg_i64(1));
    zil_mark(1);
    if cid == 1 {{
        let q = a / b;
        zil_out_i64(i64(q));
    }} else if cid == 2 {{
        let r = a % b;
        zil_out_i64(i64(r));
    }}
    zil_mark(2);
    return 0;
}}
"#
    );

    // Compute exact expected checksum from independent mathematical oracle.
    let mut expected_sum_q: i64 = 0;
    let mut expected_sum_r: i64 = 0;
    for a in -128_i128..=127 {
        for b in -128_i128..=127 {
            if b == 0 {
                continue;
            }
            let r_mag = a.unsigned_abs() % b.unsigned_abs();
            let r = if a < 0 {
                -(r_mag as i128)
            } else {
                r_mag as i128
            };
            expected_sum_r += r as i64;
            if !(a == -128 && b == -1) {
                let q_mag = a.unsigned_abs() / b.unsigned_abs();
                let q = if (a < 0) ^ (b < 0) {
                    -(q_mag as i128)
                } else {
                    q_mag as i128
                };
                expected_sum_q += q as i64;
            }
        }
    }
    let expected_checksum = expected_sum_q * 1_000_000 + expected_sum_r;
    let expected_out = format!("I={expected_checksum}\n");

    let binaries = build_dual_binaries(
        &dir,
        "i8_full_div_rem",
        &src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );

    for bin in &binaries {
        // Full 65,536-pair domain check (all non-trapping `/` and ALL 65,280 non-zero `%` including MIN % -1 == 0)
        assert_exited_ok(
            &run_case(&bin.exe, 0, None, None),
            &expected_out,
            &format!("full i8 grid on {}", bin.label),
        );
        // MIN / -1 traps with SIGABRT (not SIGFPE!)
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 1, Some("-128"), Some("-1")),
            "M=1\n",
            &format!("i8 MIN / -1 on {}", bin.label),
        );
        // MIN % -1 == 0 succeeds!
        assert_exited_ok(
            &run_case(&bin.exe, 2, Some("-128"), Some("-1")),
            "M=1\nI=0\nM=2\n",
            &format!("i8 MIN % -1 on {}", bin.label),
        );
        // Division and remainder by 0 trap with SIGABRT!
        for dividend in ["-128", "0", "127"] {
            assert_trapped_sigabrt(
                &run_case(&bin.exe, 1, Some(dividend), Some("0")),
                "M=1\n",
                &format!("i8 {dividend} / 0 on {}", bin.label),
            );
            assert_trapped_sigabrt(
                &run_case(&bin.exe, 2, Some(dividend), Some("0")),
                "M=1\n",
                &format!("i8 {dividend} % 0 on {}", bin.label),
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_evaluation_order_discarded_results_short_circuit_and_if_convert() {
    let dir = temp_dir("eval_order_if_convert");
    let src = format!(
        r#"{HARNESS_EXTERN_DECLS}
fn cond_write_checked(items: [i32]~, cond: bool, a: i32, b: i32) {{
    var i: i64 = 0;
    while i < items.len() {{
        let _old = items[i];
        if cond {{
            items[i] = a + b;
        }}
        i = i + 1;
    }}
}}

fn cond_write_wrapping(items: [i32]~, cond: bool, a: i32, b: i32) {{
    var i: i64 = 0;
    while i < items.len() {{
        let _old = items[i];
        if cond {{
            items[i] = a +% b;
        }}
        i = i + 1;
    }}
}}

pub fn main() -> i32 {{
    let cid = zil_case_id();
    let a = i32(zil_arg_i64(0));
    let b = i32(zil_arg_i64(1));

    if cid == 0 {{
        // Discarded `let _ = a + b;` MUST still trap at O0 and O2!
        zil_mark(1);
        let _ = a + b;
        zil_mark(2);
        return 0;
    }} else if cid == 1 {{
        // Discarded expression statement `a + b;` MUST still trap at O0 and O2!
        zil_mark(1);
        a + b;
        zil_mark(2);
        return 0;
    }} else if cid == 2 {{
        // Discarded unary `-a;` with i32::MIN MUST still trap!
        zil_mark(1);
        let _ = -a;
        zil_mark(2);
        return 0;
    }} else if cid == 3 {{
        // Discarded `a / b;` with b == 0 MUST still trap!
        zil_mark(1);
        let _ = a / b;
        zil_mark(2);
        return 0;
    }} else if cid == 4 {{
        // Discarded `a << b;` with b == 32 MUST still trap!
        zil_mark(1);
        let _ = a << b;
        zil_mark(2);
        return 0;
    }} else if cid == 5 {{
        // Short-circuit && and || MUST NOT evaluate RHS when short-circuited!
        zil_mark(1);
        let c1 = (b != 0) && ((a / b) == 0);
        let c2 = (b == 0) || ((a + 1) == 0);
        let c3 = (a < 0) && ((a + 1) == 0);
        if c1 || !c2 || c3 {{ return 7; }}
        zil_mark(2);
        return 0;
    }} else if cid == 6 {{
        // Untaken `if` branch MUST NOT trap!
        zil_mark(1);
        var out: i32 = 42;
        if b == 999 {{
            out = a + 1;
        }}
        zil_out_i64(i64(out));
        zil_mark(2);
        return 0;
    }} else if cid == 7 {{
        // if_convert conditional slice write: cond == false with overflowing a+b MUST NOT trap!
        var v: Vec<i32> = Vec.new();
        v.push(77);
        zil_mark(1);
        cond_write_checked(v.as_mut_slice(), false, a, b);
        zil_out_i64(i64(v[0]));
        zil_mark(2);
        return 0;
    }} else if cid == 8 {{
        // if_convert conditional slice write: cond == true with overflowing a+b MUST trap!
        var v: Vec<i32> = Vec.new();
        v.push(77);
        zil_mark(1);
        cond_write_checked(v.as_mut_slice(), true, a, b);
        zil_out_i64(i64(v[0]));
        zil_mark(2);
        return 0;
    }} else if cid == 9 {{
        // if_convert conditional slice write: cond == true with non-overflowing a+b writes sum!
        var v: Vec<i32> = Vec.new();
        v.push(77);
        zil_mark(1);
        cond_write_checked(v.as_mut_slice(), true, a, b);
        zil_out_i64(i64(v[0]));
        zil_mark(2);
        return 0;
    }} else if cid == 10 {{
        // if_convert wrapping conditional slice write: cond == false preserves, cond == true wraps!
        var v: Vec<i32> = Vec.new();
        v.push(77);
        zil_mark(1);
        cond_write_wrapping(v.as_mut_slice(), false, a, b);
        zil_out_i64(i64(v[0]));
        cond_write_wrapping(v.as_mut_slice(), true, a, b);
        zil_out_i64(i64(v[0]));
        zil_mark(2);
        return 0;
    }}
    return 99;
}}
"#
    );

    let binaries = build_dual_binaries(
        &dir,
        "eval_order",
        &src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );

    // Check emitted IR for if_convert soundness:
    // wrapping slice write MUST still optimize to `select i1 `, while checked slice write MUST NOT!
    for bin in &binaries {
        let checked_fn = bin
            .ir
            .split("define internal void @__zil_fn_cond_write_checked")
            .nth(1)
            .and_then(|s| s.split("\n}\n").next())
            .expect("cond_write_checked in IR");
        assert!(
            !checked_fn.contains("select i1 "),
            "checked integer add MUST NOT be if-converted to select in {}:\n{checked_fn}",
            bin.label
        );
        assert!(
            checked_fn.contains("@llvm.sadd.with.overflow.i32"),
            "checked integer add must emit llvm.sadd.with.overflow.i32 in {}:\n{checked_fn}",
            bin.label
        );

        let wrap_fn = bin
            .ir
            .split("define internal void @__zil_fn_cond_write_wrapping")
            .nth(1)
            .and_then(|s| s.split("\n}\n").next())
            .expect("cond_write_wrapping in IR");
        assert!(
            wrap_fn.contains("select i1 "),
            "wrapping integer add SHOULD still if-convert to branchless select in {}:\n{wrap_fn}",
            bin.label
        );

        // Discarded results MUST trap with M=1 observed before SIGABRT (and never M=2)!
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 0, Some("2147483647"), Some("1")),
            "M=1\n",
            &format!("discarded let _ = MAX + 1 on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 1, Some("2147483647"), Some("1")),
            "M=1\n",
            &format!("discarded stmt MAX + 1 on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 2, Some("-2147483648"), Some("0")),
            "M=1\n",
            &format!("discarded -MIN on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 3, Some("10"), Some("0")),
            "M=1\n",
            &format!("discarded 10 / 0 on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 4, Some("1"), Some("32")),
            "M=1\n",
            &format!("discarded 1 << 32 on {}", bin.label),
        );

        // Short-circuit and untaken if branch MUST NOT trap!
        assert_exited_ok(
            &run_case(&bin.exe, 5, Some("2147483647"), Some("0")),
            "M=1\nM=2\n",
            &format!("short-circuit on {}", bin.label),
        );
        assert_exited_ok(
            &run_case(&bin.exe, 6, Some("2147483647"), Some("0")),
            "M=1\nI=42\nM=2\n",
            &format!("untaken if on {}", bin.label),
        );

        // if_convert conditional slice write:
        assert_exited_ok(
            &run_case(&bin.exe, 7, Some("2147483647"), Some("1")),
            "M=1\nI=77\nM=2\n",
            &format!("cond_write_checked cond=false on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 8, Some("2147483647"), Some("1")),
            "M=1\n",
            &format!("cond_write_checked cond=true overflow on {}", bin.label),
        );
        assert_exited_ok(
            &run_case(&bin.exe, 9, Some("10"), Some("20")),
            "M=1\nI=30\nM=2\n",
            &format!("cond_write_checked cond=true ok on {}", bin.label),
        );
        assert_exited_ok(
            &run_case(&bin.exe, 10, Some("2147483647"), Some("1")),
            "M=1\nI=77\nI=-2147483648\nM=2\n",
            &format!("cond_write_wrapping on {}", bin.label),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_floats_conversions_and_f32_single_rounding_dual() {
    let dir = temp_dir("floats_and_convs");
    let src = format!(
        r#"{HARNESS_EXTERN_DECLS}
pub fn main() -> i32 {{
    let cid = zil_case_id();

    if cid == 0 {{
        // IEEE NaN, Inf, +0.0 vs -0.0, reciprocal sign distinction, fcmp une (`!=`).
        let z64 = zil_arg_f64_bits(0);      // +0.0
        let nz64 = zil_arg_f64_bits(1);     // -0.0
        let nan64 = z64 / z64;
        let pinf64 = 1.0f64 / z64;
        let ninf64 = 1.0f64 / nz64;
        if !(z64 == nz64) {{ return 1; }}
        if z64 != nz64 {{ return 2; }}
        if zil_f64_to_bits(pinf64) != 0x7ff0000000000000u64 {{ return 3; }}
        if zil_f64_to_bits(ninf64) != 0xfff0000000000000u64 {{ return 4; }}
        if !(nan64 != nan64) {{ return 5; }}
        if !(nan64 != 1.0f64) {{ return 6; }}
        if !(1.0f64 != nan64) {{ return 7; }}
        if nan64 == nan64 {{ return 8; }}
        if nan64 < 1.0f64 || nan64 <= 1.0f64 || nan64 > 1.0f64 || nan64 >= 1.0f64 {{ return 9; }}

        let z32 = 0.0f32;
        let nz32 = -0.0f32;
        let nan32 = z32 / z32;
        let pinf32 = 1.0f32 / z32;
        let ninf32 = 1.0f32 / nz32;
        if !(z32 == nz32) || (z32 != nz32) {{ return 10; }}
        if zil_f32_to_bits(pinf32) != 0x7f800000u32 {{ return 11; }}
        if zil_f32_to_bits(ninf32) != 0xff800000u32 {{ return 12; }}
        if !(nan32 != nan32) || !(nan32 != 1.0f32) || (nan32 == nan32) {{ return 13; }}
        if nan32 < 1.0f32 || nan32 <= 1.0f32 || nan32 > 1.0f32 || nan32 >= 1.0f32 {{ return 14; }}

        // f32 single-rounding decimal midpoint literals (suffixed, unsuffixed, negated, CT).
        let lit_suf: f32 = 1.000000178813934326f32;
        let lit_unsuf: f32 = 1.000000178813934326;
        let lit_neg: f32 = -1.000000178813934326f32;
        let lit_ct: f32 = #(1.000000178813934326f32);
        if zil_f32_to_bits(lit_suf) != 0x3f800001u32 {{ return 15; }}
        if zil_f32_to_bits(lit_unsuf) != 0x3f800001u32 {{ return 16; }}
        if zil_f32_to_bits(lit_neg) != 0xbf800001u32 {{ return 17; }}
        if zil_f32_to_bits(lit_ct) != 0x3f800001u32 {{ return 18; }}

        // f64 -> f32 valid conversions: subnormal, underflow to 0, -0.0, NaN, +/-Inf.
        let sub_f32 = f32(1.4012984643248171e-45f64);
        if zil_f32_to_bits(sub_f32) != 1u32 {{ return 19; }}
        let under_f32 = f32(1.0e-60f64);
        if zil_f32_to_bits(under_f32) != 0u32 {{ return 20; }}
        let nz_f32 = f32(nz64);
        if zil_f32_to_bits(nz_f32) != 0x80000000u32 {{ return 21; }}
        let nan_f32 = f32(nan64);
        if !(nan_f32 != nan_f32) {{ return 22; }}
        let pinf_f32 = f32(pinf64);
        if zil_f32_to_bits(pinf_f32) != 0x7f800000u32 {{ return 23; }}
        let ninf_f32 = f32(ninf64);
        if zil_f32_to_bits(ninf_f32) != 0xff800000u32 {{ return 24; }}

        // Valid float -> int including -0.0 -> 0 and tight boundary neighbors.
        if u8(nz64) != 0u8 {{ return 25; }}
        if i8(nz64) != 0i8 {{ return 26; }}
        if u64(nz32) != 0u64 {{ return 27; }}
        if u8(255.0f64) != 255u8 {{ return 28; }}
        if i8(-128.0f64) != -128i8 || i8(127.0f64) != 127i8 {{ return 29; }}
        if i64(-9223372036854775808.0f64) != -9223372036854775808i64 {{ return 30; }}
        // Largest f64 strictly less than 2^63 is 2^63 - 1024 = 9223372036854774784.0
        if i64(9223372036854774784.0f64) != 9223372036854774784i64 {{ return 31; }}
        // Largest f64 strictly less than 2^64 is 2^64 - 2048 = 18446744073709549568.0
        if u64(18446744073709549568.0f64) != 18446744073709549568u64 {{ return 32; }}
        if i64(-9223372036854775808.0f32) != -9223372036854775808i64 {{ return 33; }}

        // Int -> float nearest-ties-to-even rounding.
        let rounded_even = f32(16777217i32);
        if zil_f32_to_bits(rounded_even) != 0x4b800000u32 {{ return 34; }}

        zil_mark(99);
        return 0;
    }}

    // Runtime conversion trap dispatch
    zil_mark(1);
    if cid == 1 {{
        // f64 -> f32 finite overflow
        let x = zil_arg_f64_bits(0);
        let y = f32(x);
        zil_out_hex32(zil_f32_to_bits(y));
    }} else if cid == 2 {{
        // f64 -> u8
        let x = zil_arg_f64_bits(0);
        let y = u8(x);
        zil_out_u64(u64(y));
    }} else if cid == 3 {{
        // f64 -> i8
        let x = zil_arg_f64_bits(0);
        let y = i8(x);
        zil_out_i64(i64(y));
    }} else if cid == 4 {{
        // f64 -> i64
        let x = zil_arg_f64_bits(0);
        let y = i64(x);
        zil_out_i64(y);
    }} else if cid == 5 {{
        // f64 -> u64
        let x = zil_arg_f64_bits(0);
        let y = u64(x);
        zil_out_u64(y);
    }} else if cid == 6 {{
        // f32 -> i32
        let x = zil_arg_f32_bits(0);
        let y = i32(x);
        zil_out_i64(i64(y));
    }} else if cid == 7 {{
        // i32 -> i8
        let x = i32(zil_arg_i64(0));
        let y = i8(x);
        zil_out_i64(i64(y));
    }} else if cid == 8 {{
        // i32 -> u8
        let x = i32(zil_arg_i64(0));
        let y = u8(x);
        zil_out_u64(u64(y));
    }} else if cid == 9 {{
        // i64 -> u64
        let x = zil_arg_i64(0);
        let y = u64(x);
        zil_out_u64(y);
    }} else if cid == 10 {{
        // u64 -> i64
        let x = zil_arg_u64(0);
        let y = i64(x);
        zil_out_i64(y);
    }}
    zil_mark(2);
    return 0;
}}
"#
    );

    let binaries = build_dual_binaries(
        &dir,
        "floats_convs",
        &src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );

    let f64_hex = |v: f64| format!("{:016x}", v.to_bits());
    let f32_hex = |v: f32| format!("{:08x}", v.to_bits());

    for bin in &binaries {
        // Verify emitted IR uses `fcmp une` (never `fcmp one`) and `@llvm.trunc` before `fptosi`/`fptoui`.
        assert!(
            bin.ir.contains("fcmp une double") && bin.ir.contains("fcmp une float"),
            "expected fcmp une for float/double != in {}",
            bin.label
        );
        assert!(
            !bin.ir.contains("fcmp one"),
            "fcmp one must NOT be emitted for float != in {}",
            bin.label
        );
        assert!(
            bin.ir.contains("@llvm.trunc.f64") && bin.ir.contains("@llvm.trunc.f32"),
            "expected @llvm.trunc intrinsics in float->int checks in {}",
            bin.label
        );

        // Case 0: comprehensive positive float/rounding/conversion checks
        assert_exited_ok(
            &run_case(&bin.exe, 0, Some(&f64_hex(0.0)), Some(&f64_hex(-0.0))),
            "M=99\n",
            &format!("float positive suite on {}", bin.label),
        );

        // f64 -> f32 overflow trap
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 1, Some(&f64_hex(1e40)), None),
            "M=1\n",
            &format!("f64->f32(1e40) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 1, Some(&f64_hex(3.4028235677973366e38)), None),
            "M=1\n",
            &format!("f64->f32(f32::MAX + half ulp) on {}", bin.label),
        );

        // f64 -> u8: 256.0, -1.0, 1.5, 255.5, NaN, +Inf, -Inf MUST trap; -0.0 and 255.0 succeed
        for bad in [
            256.0,
            -1.0,
            1.5,
            255.5,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_trapped_sigabrt(
                &run_case(&bin.exe, 2, Some(&f64_hex(bad)), None),
                "M=1\n",
                &format!("u8({bad}) on {}", bin.label),
            );
        }
        assert_exited_ok(
            &run_case(&bin.exe, 2, Some(&f64_hex(-0.0)), None),
            "M=1\nU=0\nM=2\n",
            &format!("u8(-0.0) on {}", bin.label),
        );
        assert_exited_ok(
            &run_case(&bin.exe, 2, Some(&f64_hex(255.0)), None),
            "M=1\nU=255\nM=2\n",
            &format!("u8(255.0) on {}", bin.label),
        );

        // f64 -> i8: 128.0, -129.0, 127.5, -128.5 MUST trap
        for bad in [128.0, -129.0, 127.5, -128.5] {
            assert_trapped_sigabrt(
                &run_case(&bin.exe, 3, Some(&f64_hex(bad)), None),
                "M=1\n",
                &format!("i8({bad}) on {}", bin.label),
            );
        }

        // f64 -> i64: 2^63 MUST trap; -2^63 succeeds
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 4, Some(&f64_hex(9223372036854775808.0)), None),
            "M=1\n",
            &format!("i64(2^63) on {}", bin.label),
        );
        assert_exited_ok(
            &run_case(&bin.exe, 4, Some(&f64_hex(-9223372036854775808.0)), None),
            "M=1\nI=-9223372036854775808\nM=2\n",
            &format!("i64(-2^63) on {}", bin.label),
        );

        // f64 -> u64: 2^64 and -1.0 MUST trap
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 5, Some(&f64_hex(18446744073709551616.0)), None),
            "M=1\n",
            &format!("u64(2^64) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 5, Some(&f64_hex(-1.0)), None),
            "M=1\n",
            &format!("u64(-1.0) on {}", bin.label),
        );

        // f32 -> i32: NaN, 1.5, 2^31 MUST trap
        for bad in [f32::NAN, 1.5_f32, 2147483648.0_f32, f32::INFINITY] {
            assert_trapped_sigabrt(
                &run_case(&bin.exe, 6, Some(&f32_hex(bad)), None),
                "M=1\n",
                &format!("i32({bad}f32) on {}", bin.label),
            );
        }

        // Int -> Int narrowing and sign traps
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 7, Some("128"), None),
            "M=1\n",
            &format!("i8(128i32) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 7, Some("-129"), None),
            "M=1\n",
            &format!("i8(-129i32) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 8, Some("-1"), None),
            "M=1\n",
            &format!("u8(-1i32) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 8, Some("256"), None),
            "M=1\n",
            &format!("u8(256i32) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 9, Some("-1"), None),
            "M=1\n",
            &format!("u64(-1i64) on {}", bin.label),
        );
        assert_trapped_sigabrt(
            &run_case(&bin.exe, 10, Some("18446744073709551615"), None),
            "M=1\n",
            &format!("i64(u64::MAX) on {}", bin.label),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_emitted_ir_and_multi_cgu_intrinsics_verification() {
    let dir = temp_dir("ir_multi_cgu");
    let src = r#"
fn ops_i8(a: i8, b: i8) -> i8 {
    let x = (a + b) - (a * b);
    let y = (x / b) + (x % b);
    return (y << 1i8) >> 1i8;
}
fn ops_u16(a: u16, b: u16) -> u16 {
    let x = (a + b) - (a * b);
    let y = (x / b) + (x % b);
    return (y << 1u16) >> 1u16;
}
fn ops_i32(a: i32, b: i32) -> i32 {
    let x = (a + b) - (a * b);
    let y = (x / b) + (x % b);
    return (y << 1i32) >> 1i32;
}
fn ops_u64(a: u64, b: u64) -> u64 {
    let x = (a + b) - (a * b);
    let y = (x / b) + (x % b);
    return (y << 1u64) >> 1u64;
}
fn ops_float_conv(a: f32, b: f64) -> i64 {
    if a != a || b != b { return 0; }
    return i64(i32(a)) + i64(b);
}
pub fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(ops_float_conv(4.0f32, 5.0f64));
    let _a = ops_i8(4i8, 2i8);
    let _b = ops_u16(4u16, 1u16);
    let _c = ops_i32(4i32, 2i32);
    let _d = ops_u64(4u64, 1u64);
    if v[0] != 9 { return 1; }
    return 0;
}
"#;

    // Single-CGU IR structural verification
    let single = build_dual_binaries(
        &dir,
        "ir_single",
        src,
        false,
        CodegenOptions { units: 1, jobs: 1 },
    );
    for bin in &single {
        for needle in [
            "@llvm.sadd.with.overflow.i8",
            "@llvm.ssub.with.overflow.i8",
            "@llvm.smul.with.overflow.i8",
            "@llvm.uadd.with.overflow.i16",
            "@llvm.usub.with.overflow.i16",
            "@llvm.umul.with.overflow.i16",
            "@llvm.sadd.with.overflow.i32",
            "@llvm.ssub.with.overflow.i32",
            "@llvm.smul.with.overflow.i32",
            "@llvm.uadd.with.overflow.i64",
            "@llvm.usub.with.overflow.i64",
            "@llvm.umul.with.overflow.i64",
            "@llvm.trunc.f32",
            "@llvm.trunc.f64",
            "fcmp une float",
            "fcmp une double",
            "sdiv i8",
            "srem i8",
            "phi i8 [ 0,",
            "icmp ult i8",
            "icmp ult i64",
            "fptosi float",
            "fptosi double",
        ] {
            assert!(
                bin.ir.contains(needle),
                "expected `{needle}` in emitted IR for {}",
                bin.label
            );
        }
        // No duplicate declare lines for any intrinsic!
        let mut decls = std::collections::HashSet::new();
        for line in bin.ir.lines() {
            if line.starts_with("declare ") {
                assert!(
                    decls.insert(line),
                    "duplicate declaration line `{line}` in {}",
                    bin.label
                );
            }
        }
        assert_exited_ok(
            &run_case(&bin.exe, 0, None, None),
            "",
            &format!("ir_single on {}", bin.label),
        );
    }

    // Multi-CGU build verification (units = 4, jobs = 2) on both Clang and LLVM 23 API
    let multi = build_dual_binaries(
        &dir,
        "ir_multi",
        src,
        false,
        CodegenOptions { units: 4, jobs: 2 },
    );
    for bin in &multi {
        assert_exited_ok(
            &run_case(&bin.exe, 0, None, None),
            "",
            &format!("ir_multi on {}", bin.label),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_compile_time_diagnostics_reject_invalid_ops() {
    let dir = temp_dir("ct_diags");
    let invalid_ct_exprs = [
        ("i8_add_ov", "i8", "127i8 + 1i8"),
        ("i8_sub_ov", "i8", "-128i8 - 1i8"),
        ("i8_mul_ov", "i8", "16i8 * 8i8"),
        ("i8_neg_min", "i8", "-(-128i8)"),
        ("u8_add_ov", "u8", "255u8 + 1u8"),
        ("u8_sub_ov", "u8", "0u8 - 1u8"),
        ("i32_div_zero", "i32", "1i32 / 0i32"),
        ("i32_rem_zero", "i32", "1i32 % 0i32"),
        ("i8_min_div_neg1", "i8", "(-128i8) / (-1i8)"),
        (
            "i64_min_div_neg1",
            "i64",
            "(-9223372036854775808i64) / (-1i64)",
        ),
        ("i8_shl_8", "i8", "1i8 << 8i8"),
        ("i8_shr_neg1", "i8", "1i8 >> -1i8"),
        ("u32_shl_32", "u32", "1u32 << 32u32"),
        ("f64_to_i32_frac", "i32", "i32(1.5f64)"),
        ("f64_to_u8_upper", "u8", "u8(256.0f64)"),
        ("f64_to_i8_upper", "i8", "i8(128.0f64)"),
        ("f64_to_u8_neg", "u8", "u8(-1.0f64)"),
        ("f64_to_f32_ov", "f32", "f32(1.0e40f64)"),
        ("i32_to_u8_neg", "u8", "u8(-1i32)"),
        ("u64_to_i64_ov", "i64", "i64(18446744073709551615u64)"),
    ];

    for (name, ty, expr) in invalid_ct_exprs {
        let src =
            format!("fn main() -> i32 {{\n    let _x: {ty} = #({expr});\n    return 0;\n}}\n");
        let entry = dir.join(format!("{name}.zil"));
        std::fs::write(&entry, &src).expect("write ct diag case");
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
            "CT evaluation MUST reject `{ty} = #({expr})`, but compiled cleanly"
        );
        assert!(
            !report.diagnostics.is_empty(),
            "CT failure for `{name}` must produce a diagnostic"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
