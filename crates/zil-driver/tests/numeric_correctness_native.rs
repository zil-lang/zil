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

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

const NUMERIC_HARNESS_C: &str = r#"
#define _CRT_SECURE_NO_WARNINGS 1
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <signal.h>
#include <unistd.h>
#endif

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
    uint32_t bits = s ? (uint32_t)strtoull(s, NULL, 16) : 0;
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

void __zil_neg_exit42(void) {
    exit(42);
}

void __zil_neg_hw_div0(void) {
#ifdef _WIN32
    RaiseException(0xC0000094u, EXCEPTION_NONCONTINUABLE, 0, NULL);
#else
    raise(SIGFPE);
    _exit(136);
#endif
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
struct NativeOutcome {
    success: bool,
    code: Option<i32>,
    signal: Option<i32>,
    stdout: String,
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
        let exe = dir.join(format!("{name}-{label}{}", std::env::consts::EXE_SUFFIX));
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
        let ir = std::fs::read_to_string(ir_path)
            .expect("read emitted IR")
            .replace("\r\n", "\n");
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
    let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        out.status.signal()
    };
    #[cfg(not(unix))]
    let signal = None;
    NativeOutcome {
        success: out.status.success(),
        code: out.status.code(),
        signal,
        stdout,
    }
}

fn assert_exited_ok(outcome: &NativeOutcome, expected_stdout: &str, ctx: &str) {
    assert!(
        outcome.success && outcome.code == Some(0) && outcome.signal.is_none(),
        "expected normal exit 0 for {ctx}, got {outcome:?}"
    );
    assert_eq!(
        outcome.stdout, expected_stdout,
        "expected stdout {expected_stdout:?} for {ctx}, got {outcome:?}"
    );
}

/// Exact Windows MSVC UCRT `abort()` termination codes:
/// - `3`: UCRT `abort()` `_exit(3)`
/// - `0xC000_0409` (`-1073740791`): `STATUS_STACK_BUFFER_OVERRUN` / `__fastfail(FAST_FAIL_FATAL_APP_EXIT)`
/// - `0x4000_0015` (`1073741845`): `STATUS_FATAL_APP_EXIT`
///
/// None of these overlap with normal exit codes (`0`, `1`, `42`, `99`) or hardware CPU fault
/// status codes (`0xC0000094` `STATUS_INTEGER_DIVIDE_BY_ZERO`, `0xC0000095`
/// `STATUS_INTEGER_OVERFLOW`, `0xC0000005` `STATUS_ACCESS_VIOLATION`, `0xC000001D`
/// `STATUS_ILLEGAL_INSTRUCTION`, `0xC0000096` `STATUS_PRIVILEGED_INSTRUCTION`).
const WINDOWS_ABORT_EXIT_CODES: [i32; 3] = [3, 0xC000_0409u32 as i32, 0x4000_0015u32 as i32];

fn is_valid_windows_abort_exit_code(code: i32) -> bool {
    WINDOWS_ABORT_EXIT_CODES.contains(&code)
}

fn validate_trapped_abort_for_platform(
    outcome: &NativeOutcome,
    expected_stdout: &str,
    ctx: &str,
    is_windows: bool,
) -> Result<(), String> {
    if expected_stdout.is_empty() {
        return Err(format!(
            "trap assertion must verify a non-empty pre-trap marker for {ctx}"
        ));
    }
    if outcome.success {
        return Err(format!(
            "expected runtime abort trap for {ctx}, but process exited cleanly: {outcome:?}"
        ));
    }
    if is_windows {
        if !outcome.code.is_some_and(is_valid_windows_abort_exit_code) {
            let code_desc = outcome
                .code
                .map(|c| format!("0x{:08X} ({c})", c as u32))
                .unwrap_or_else(|| "None".to_string());
            return Err(format!(
                "expected Windows UCRT abort() exit code (3, 0xC0000409, or 0x40000015) for {ctx}, got code={code_desc} ({outcome:?})"
            ));
        }
    } else if outcome.signal != Some(6) {
        return Err(format!("expected SIGABRT (6) for {ctx}, got {outcome:?}"));
    }
    if outcome.stdout != expected_stdout {
        return Err(format!(
            "expected pre-trap stdout {expected_stdout:?} (without post-trap marker) for {ctx}, got {outcome:?}"
        ));
    }
    Ok(())
}

fn format_observed_trap_code(outcome: &NativeOutcome) -> String {
    if cfg!(windows) {
        match outcome.code {
            Some(c) => format!("0x{:08X}({c})", c as u32),
            None => "code=None".to_string(),
        }
    } else {
        match outcome.signal {
            Some(6) => "SIGABRT(6)".to_string(),
            Some(sig) => format!("SIG({sig})"),
            None => match outcome.code {
                Some(c) => format!("code={c}"),
                None => "code=None".to_string(),
            },
        }
    }
}

fn assert_trapped_abort(outcome: &NativeOutcome, expected_stdout: &str, ctx: &str) {
    if let Err(err) =
        validate_trapped_abort_for_platform(outcome, expected_stdout, ctx, cfg!(windows))
    {
        panic!("{err}");
    }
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

/// Compiles and verifies a single-module ZIL program for Body IR interpretation.
fn compile_verified_for_interp(src: &str) -> zil_check::VerifiedModule {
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
        resolved_imports: None,
    }];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("interp source must lower cleanly");
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 1_000_000 })
        .expect("interp source must solve cleanly");
    zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 1_000_000 },
    )
    .expect("verified module")
}

fn eval_verified_fn(
    verified: &zil_check::VerifiedModule,
    entry_name: &str,
) -> Result<zil_interp::Value, zil_interp::EvalError> {
    let m = verified.module();
    let fn_idx = m
        .functions
        .iter()
        .position(|f| f.name == entry_name || f.name.ends_with(&format!(".{entry_name}")))
        .unwrap_or_else(|| panic!("missing function {entry_name}"));
    zil_interp::evaluate(
        verified,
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
                        assert_trapped_abort(&outcome, "M=1\n", &ctx);
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Clone, Debug)]
enum SharedExpect {
    Int {
        ty: zil_ir::body::IntTy,
        zil_ty: &'static str,
        bits: u128,
        zil_lit: String,
    },
    Bool(bool),
    F32Bits(u32),
    F64Bits(u64),
    Trap {
        zil_ty: &'static str,
        kind: zil_ir::body::TrapKind,
    },
}

struct SharedScalarCase {
    name: String,
    expr: String,
    expect: SharedExpect,
}

fn zil_int_lit(v: i128, tname: &str) -> String {
    if v < 0 {
        format!("({v}{tname})")
    } else {
        format!("{v}{tname}")
    }
}

fn push_shared_int(
    cases: &mut Vec<SharedScalarCase>,
    name: impl Into<String>,
    expr: impl Into<String>,
    ty: zil_ir::body::IntTy,
    zil_ty: &'static str,
    spec: OracleIntTy,
    val: i128,
) {
    cases.push(SharedScalarCase {
        name: name.into(),
        expr: expr.into(),
        expect: SharedExpect::Int {
            ty,
            zil_ty,
            bits: (val as u128) & spec.mask(),
            zil_lit: zil_int_lit(val, zil_ty),
        },
    });
}

fn push_shared_trap(
    cases: &mut Vec<SharedScalarCase>,
    name: impl Into<String>,
    expr: impl Into<String>,
    zil_ty: &'static str,
    kind: zil_ir::body::TrapKind,
) {
    cases.push(SharedScalarCase {
        name: name.into(),
        expr: expr.into(),
        expect: SharedExpect::Trap { zil_ty, kind },
    });
}

fn build_shared_scalar_cases() -> Vec<SharedScalarCase> {
    use zil_ir::body::{IntTy, TrapKind};

    let mut cases = Vec::new();

    // 1. All 10 integer widths: checked, wrapping, div/rem (MIN/-1, MIN%-1, /0, %0), shifts (-1/0/N-1/N), bitwise !
    let int_specs: [(IntTy, &'static str, OracleIntTy); 10] = [
        (
            IntTy::I8,
            "i8",
            OracleIntTy {
                signed: true,
                bits: 8,
            },
        ),
        (
            IntTy::U8,
            "u8",
            OracleIntTy {
                signed: false,
                bits: 8,
            },
        ),
        (
            IntTy::I16,
            "i16",
            OracleIntTy {
                signed: true,
                bits: 16,
            },
        ),
        (
            IntTy::U16,
            "u16",
            OracleIntTy {
                signed: false,
                bits: 16,
            },
        ),
        (
            IntTy::I32,
            "i32",
            OracleIntTy {
                signed: true,
                bits: 32,
            },
        ),
        (
            IntTy::U32,
            "u32",
            OracleIntTy {
                signed: false,
                bits: 32,
            },
        ),
        (
            IntTy::I64,
            "i64",
            OracleIntTy {
                signed: true,
                bits: 64,
            },
        ),
        (
            IntTy::U64,
            "u64",
            OracleIntTy {
                signed: false,
                bits: 64,
            },
        ),
        (
            IntTy::Isize,
            "isize",
            OracleIntTy {
                signed: true,
                bits: 64,
            },
        ),
        (
            IntTy::Usize,
            "usize",
            OracleIntTy {
                signed: false,
                bits: 64,
            },
        ),
    ];

    for (ty, tname, spec) in int_specs {
        let min = spec.min();
        let max = spec.max();
        let n = i128::from(spec.bits);
        let min_l = zil_int_lit(min, tname);
        let max_l = zil_int_lit(max, tname);
        let max_m1_l = zil_int_lit(max - 1, tname);
        let min_p1_l = zil_int_lit(min + 1, tname);

        // Checked endpoints (value)
        push_shared_int(
            &mut cases,
            format!("{tname}_add_endpoint"),
            format!("{max_m1_l} + 1{tname}"),
            ty,
            tname,
            spec,
            spec.add(max - 1, 1).unwrap(),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_sub_endpoint"),
            format!("{min_p1_l} - 1{tname}"),
            ty,
            tname,
            spec,
            spec.sub(min + 1, 1).unwrap(),
        );
        // Wrapping +% / -% / *% (value)
        push_shared_int(
            &mut cases,
            format!("{tname}_wrap_add"),
            format!("{max_l} +% 1{tname}"),
            ty,
            tname,
            spec,
            spec.wrap(max + 1),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_wrap_sub"),
            format!("{min_l} -% 1{tname}"),
            ty,
            tname,
            spec,
            spec.wrap(min - 1),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_wrap_mul"),
            format!("{max_l} *% 2{tname}"),
            ty,
            tname,
            spec,
            spec.wrap(max.wrapping_mul(2)),
        );
        // Normal div/rem (value)
        push_shared_int(
            &mut cases,
            format!("{tname}_div_two"),
            format!("{max_l} / 2{tname}"),
            ty,
            tname,
            spec,
            spec.div(max, 2).unwrap(),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_rem_two"),
            format!("{max_l} % 2{tname}"),
            ty,
            tname,
            spec,
            spec.rem(max, 2).unwrap(),
        );
        // Shifts 0 and N-1 (value)
        push_shared_int(
            &mut cases,
            format!("{tname}_shl_0"),
            format!("1{tname} << 0{tname}"),
            ty,
            tname,
            spec,
            spec.shl(1, 0).unwrap(),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_shl_nm1"),
            format!("1{tname} << {}{tname}", n - 1),
            ty,
            tname,
            spec,
            spec.shl(1, n - 1).unwrap(),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_shr_0"),
            format!("{max_l} >> 0{tname}"),
            ty,
            tname,
            spec,
            spec.shr(max, 0).unwrap(),
        );
        push_shared_int(
            &mut cases,
            format!("{tname}_shr_nm1"),
            format!("{max_l} >> {}{tname}", n - 1),
            ty,
            tname,
            spec,
            spec.shr(max, n - 1).unwrap(),
        );
        // Bitwise NOT (value)
        push_shared_int(
            &mut cases,
            format!("{tname}_bitnot_zero"),
            format!("!0{tname}"),
            ty,
            tname,
            spec,
            spec.wrap(!0),
        );

        // Checked arithmetic / div0 / rem0 / shift N traps
        push_shared_trap(
            &mut cases,
            format!("{tname}_add_ov"),
            format!("{max_l} + 1{tname}"),
            tname,
            TrapKind::Overflow,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_sub_ov"),
            format!("{min_l} - 1{tname}"),
            tname,
            TrapKind::Overflow,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_mul_ov"),
            format!("{max_l} * 2{tname}"),
            tname,
            TrapKind::Overflow,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_div_zero"),
            format!("1{tname} / 0{tname}"),
            tname,
            TrapKind::DivideByZero,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_rem_zero"),
            format!("1{tname} % 0{tname}"),
            tname,
            TrapKind::DivideByZero,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_shl_n"),
            format!("1{tname} << {n}{tname}"),
            tname,
            TrapKind::Overflow,
        );
        push_shared_trap(
            &mut cases,
            format!("{tname}_shr_n"),
            format!("1{tname} >> {n}{tname}"),
            tname,
            TrapKind::Overflow,
        );

        if spec.signed {
            // Signed MIN % -1 == 0, MIN >> (N-1) == -1, -MAX (value)
            push_shared_int(
                &mut cases,
                format!("{tname}_min_rem_neg1"),
                format!("{min_l} % (-1{tname})"),
                ty,
                tname,
                spec,
                spec.rem(min, -1).unwrap(),
            );
            push_shared_int(
                &mut cases,
                format!("{tname}_min_shr_nm1"),
                format!("{min_l} >> {}{tname}", n - 1),
                ty,
                tname,
                spec,
                spec.shr(min, n - 1).unwrap(),
            );
            push_shared_int(
                &mut cases,
                format!("{tname}_neg_max"),
                format!("-{max_l}"),
                ty,
                tname,
                spec,
                spec.neg(max).unwrap(),
            );
            // Signed -MIN, MIN / -1, shift by -1 (trap)
            push_shared_trap(
                &mut cases,
                format!("{tname}_neg_min"),
                format!("-{min_l}"),
                tname,
                TrapKind::Overflow,
            );
            push_shared_trap(
                &mut cases,
                format!("{tname}_min_div_neg1"),
                format!("{min_l} / (-1{tname})"),
                tname,
                TrapKind::Overflow,
            );
            push_shared_trap(
                &mut cases,
                format!("{tname}_shl_neg1"),
                format!("1{tname} << (-1{tname})"),
                tname,
                TrapKind::Overflow,
            );
            push_shared_trap(
                &mut cases,
                format!("{tname}_shr_neg1"),
                format!("1{tname} >> (-1{tname})"),
                tname,
                TrapKind::Overflow,
            );
        }
    }

    // 2. IEEE floats: NaN !=, +0.0 == -0.0, +/-Inf reciprocals, f32 midpoint literal, f64->f32, int->float
    for (name, expr, expected) in [
        (
            "nan64_ne_nan64",
            "(0.0f64 / 0.0f64) != (0.0f64 / 0.0f64)",
            true,
        ),
        ("nan64_ne_one", "(0.0f64 / 0.0f64) != 1.0f64", true),
        ("one_ne_nan64", "1.0f64 != (0.0f64 / 0.0f64)", true),
        (
            "nan64_eq_nan64",
            "(0.0f64 / 0.0f64) == (0.0f64 / 0.0f64)",
            false,
        ),
        (
            "nan32_ne_nan32",
            "(0.0f32 / 0.0f32) != (0.0f32 / 0.0f32)",
            true,
        ),
        ("nan32_ne_one", "(0.0f32 / 0.0f32) != 1.0f32", true),
        ("pzero64_eq_nzero64", "0.0f64 == -0.0f64", true),
        ("pzero64_ne_nzero64", "0.0f64 != -0.0f64", false),
        ("pzero32_eq_nzero32", "0.0f32 == -0.0f32", true),
        // Short-circuit && and || must skip trapping RHS in CT, interp, and native
        (
            "short_circuit_and_div0",
            "(0i32 != 0i32) && ((1i32 / 0i32) == 0i32)",
            false,
        ),
        (
            "short_circuit_or_add_ov",
            "(0i32 == 0i32) || ((2147483647i32 + 1i32) == 0i32)",
            true,
        ),
        (
            "short_circuit_and_min_div_neg1",
            "(0i32 == 1i32) && (((-128i8) / (-1i8)) == 0i8)",
            false,
        ),
        (
            "short_circuit_or_shift_oob",
            "(1i32 == 1i32) || ((1i8 << 8i8) == 0i8)",
            true,
        ),
    ] {
        cases.push(SharedScalarCase {
            name: name.into(),
            expr: expr.into(),
            expect: SharedExpect::Bool(expected),
        });
    }

    for (name, expr, bits) in [
        ("recip_pzero32", "1.0f32 / 0.0f32", 0x7f80_0000_u32),
        ("recip_nzero32", "1.0f32 / (-0.0f32)", 0xff80_0000_u32),
        (
            "f32_midpoint_suffixed",
            "1.000000178813934326f32",
            0x3f80_0001_u32,
        ),
        (
            "f32_midpoint_unsuffixed",
            "{ let v: f32 = 1.000000178813934326; v }",
            0x3f80_0001_u32,
        ),
        (
            "f32_midpoint_neg",
            "-1.000000178813934326f32",
            0xbf80_0001_u32,
        ),
        (
            "f64_to_f32_min_subnormal",
            "f32(1.4012984643248171e-45f64)",
            0x0000_0001_u32,
        ),
        (
            "f64_to_f32_underflow_zero",
            "f32(1.0e-60f64)",
            0x0000_0000_u32,
        ),
        ("f64_to_f32_neg_zero", "f32(-0.0f64)", 0x8000_0000_u32),
        (
            "i32_to_f32_ties_to_even",
            "f32(16777217i32)",
            0x4b80_0000_u32,
        ),
    ] {
        cases.push(SharedScalarCase {
            name: name.into(),
            expr: expr.into(),
            expect: SharedExpect::F32Bits(bits),
        });
    }

    for (name, expr, bits) in [
        (
            "recip_pzero64",
            "1.0f64 / 0.0f64",
            0x7ff0_0000_0000_0000_u64,
        ),
        (
            "recip_nzero64",
            "1.0f64 / (-0.0f64)",
            0xfff0_0000_0000_0000_u64,
        ),
    ] {
        cases.push(SharedScalarCase {
            name: name.into(),
            expr: expr.into(),
            expect: SharedExpect::F64Bits(bits),
        });
    }

    push_shared_trap(
        &mut cases,
        "f64_to_f32_overflow_huge",
        "f32(1.0e40f64)",
        "f32",
        TrapKind::Conversion,
    );
    push_shared_trap(
        &mut cases,
        "f64_to_f32_overflow_half_ulp",
        "f32(3.4028235677973366e38f64)",
        "f32",
        TrapKind::Conversion,
    );

    // 3. Float-to-int half-open bounds & tight neighbors (valid + traps)
    let u8_spec = OracleIntTy {
        signed: false,
        bits: 8,
    };
    let i8_spec = OracleIntTy {
        signed: true,
        bits: 8,
    };
    let i32_spec = OracleIntTy {
        signed: true,
        bits: 32,
    };
    let u32_spec = OracleIntTy {
        signed: false,
        bits: 32,
    };
    let i64_spec = OracleIntTy {
        signed: true,
        bits: 64,
    };
    let u64_spec = OracleIntTy {
        signed: false,
        bits: 64,
    };

    push_shared_int(
        &mut cases,
        "f2i_u8_neg_zero_f64",
        "u8(-0.0f64)",
        IntTy::U8,
        "u8",
        u8_spec,
        0,
    );
    push_shared_int(
        &mut cases,
        "f2i_i8_neg_zero_f64",
        "i8(-0.0f64)",
        IntTy::I8,
        "i8",
        i8_spec,
        0,
    );
    push_shared_int(
        &mut cases,
        "f2i_u64_neg_zero_f32",
        "u64(-0.0f32)",
        IntTy::U64,
        "u64",
        u64_spec,
        0,
    );
    push_shared_int(
        &mut cases,
        "f2i_u8_max_f64",
        "u8(255.0f64)",
        IntTy::U8,
        "u8",
        u8_spec,
        255,
    );
    push_shared_int(
        &mut cases,
        "f2i_i8_min_f64",
        "i8(-128.0f64)",
        IntTy::I8,
        "i8",
        i8_spec,
        -128,
    );
    push_shared_int(
        &mut cases,
        "f2i_i8_max_f64",
        "i8(127.0f64)",
        IntTy::I8,
        "i8",
        i8_spec,
        127,
    );
    push_shared_int(
        &mut cases,
        "f2i_i32_min_f64",
        "i32(-2147483648.0f64)",
        IntTy::I32,
        "i32",
        i32_spec,
        -2_147_483_648,
    );
    push_shared_int(
        &mut cases,
        "f2i_i32_max_f64",
        "i32(2147483647.0f64)",
        IntTy::I32,
        "i32",
        i32_spec,
        2_147_483_647,
    );
    push_shared_int(
        &mut cases,
        "f2i_u32_max_f64",
        "u32(4294967295.0f64)",
        IntTy::U32,
        "u32",
        u32_spec,
        4_294_967_295,
    );
    push_shared_int(
        &mut cases,
        "f2i_i64_neg_2p63_f64",
        "i64(-9223372036854775808.0f64)",
        IntTy::I64,
        "i64",
        i64_spec,
        -9_223_372_036_854_775_808,
    );
    push_shared_int(
        &mut cases,
        "f2i_i64_neighbor_below_2p63_f64",
        "i64(9223372036854774784.0f64)",
        IntTy::I64,
        "i64",
        i64_spec,
        9_223_372_036_854_774_784,
    );
    push_shared_int(
        &mut cases,
        "f2i_u64_neighbor_below_2p64_f64",
        "u64(18446744073709549568.0f64)",
        IntTy::U64,
        "u64",
        u64_spec,
        18_446_744_073_709_549_568,
    );
    push_shared_int(
        &mut cases,
        "f2i_i64_neg_2p63_f32",
        "i64(-9223372036854775808.0f32)",
        IntTy::I64,
        "i64",
        i64_spec,
        -9_223_372_036_854_775_808,
    );
    push_shared_int(
        &mut cases,
        "f2i_isize_neg_2p63_f64",
        "isize(-9223372036854775808.0f64)",
        IntTy::Isize,
        "isize",
        i64_spec,
        -9_223_372_036_854_775_808,
    );
    push_shared_int(
        &mut cases,
        "f2i_usize_neighbor_below_2p64_f64",
        "usize(18446744073709549568.0f64)",
        IntTy::Usize,
        "usize",
        u64_spec,
        18_446_744_073_709_549_568,
    );

    for (name, ty, expr) in [
        ("f2i_u8_upper_256", "u8", "u8(256.0f64)"),
        ("f2i_u8_neg1", "u8", "u8(-1.0f64)"),
        ("f2i_u8_frac", "u8", "u8(1.5f64)"),
        ("f2i_u8_nan", "u8", "u8(0.0f64 / 0.0f64)"),
        ("f2i_u8_pinf", "u8", "u8(1.0f64 / 0.0f64)"),
        ("f2i_u8_ninf", "u8", "u8((-1.0f64) / 0.0f64)"),
        ("f2i_i8_upper_128", "i8", "i8(128.0f64)"),
        ("f2i_i8_lower_neg129", "i8", "i8(-129.0f64)"),
        ("f2i_i8_frac", "i8", "i8(127.5f64)"),
        ("f2i_i32_upper_2p31_f64", "i32", "i32(2147483648.0f64)"),
        ("f2i_i32_frac_f64", "i32", "i32(1.5f64)"),
        ("f2i_i32_upper_2p31_f32", "i32", "i32(2147483648.0f32)"),
        ("f2i_u32_upper_2p32", "u32", "u32(4294967296.0f64)"),
        ("f2i_i64_upper_2p63", "i64", "i64(9223372036854775808.0f64)"),
        (
            "f2i_u64_upper_2p64",
            "u64",
            "u64(18446744073709551616.0f64)",
        ),
        ("f2i_u64_neg1", "u64", "u64(-1.0f64)"),
    ] {
        push_shared_trap(&mut cases, name, expr, ty, TrapKind::Conversion);
    }

    // 4. Int-to-int narrowing & sign conversions (valid + traps)
    push_shared_int(
        &mut cases,
        "i2i_i8_from_i32_min",
        "i8(-128i32)",
        IntTy::I8,
        "i8",
        i8_spec,
        -128,
    );
    push_shared_int(
        &mut cases,
        "i2i_i8_from_i32_max",
        "i8(127i32)",
        IntTy::I8,
        "i8",
        i8_spec,
        127,
    );
    push_shared_int(
        &mut cases,
        "i2i_u8_from_i32_zero",
        "u8(0i32)",
        IntTy::U8,
        "u8",
        u8_spec,
        0,
    );
    push_shared_int(
        &mut cases,
        "i2i_u8_from_i32_max",
        "u8(255i32)",
        IntTy::U8,
        "u8",
        u8_spec,
        255,
    );
    push_shared_int(
        &mut cases,
        "i2i_i64_from_u64_i64max",
        "i64(9223372036854775807u64)",
        IntTy::I64,
        "i64",
        i64_spec,
        9_223_372_036_854_775_807,
    );
    push_shared_int(
        &mut cases,
        "i2i_u64_from_i64_i64max",
        "u64(9223372036854775807i64)",
        IntTy::U64,
        "u64",
        u64_spec,
        9_223_372_036_854_775_807,
    );
    push_shared_int(
        &mut cases,
        "i2i_isize_from_i64_min",
        "isize(-9223372036854775808i64)",
        IntTy::Isize,
        "isize",
        i64_spec,
        -9_223_372_036_854_775_808,
    );
    push_shared_int(
        &mut cases,
        "i2i_usize_from_u64_max",
        "usize(18446744073709551615u64)",
        IntTy::Usize,
        "usize",
        u64_spec,
        18_446_744_073_709_551_615,
    );

    for (name, ty, expr) in [
        ("i2i_i8_from_i32_128", "i8", "i8(128i32)"),
        ("i2i_i8_from_i32_neg129", "i8", "i8(-129i32)"),
        ("i2i_u8_from_i32_neg1", "u8", "u8(-1i32)"),
        ("i2i_u8_from_i32_256", "u8", "u8(256i32)"),
        ("i2i_u64_from_i64_neg1", "u64", "u64(-1i64)"),
        (
            "i2i_i64_from_u64_2p63",
            "i64",
            "i64(9223372036854775808u64)",
        ),
        (
            "i2i_i64_from_u64_max",
            "i64",
            "i64(18446744073709551615u64)",
        ),
        ("i2i_usize_from_isize_neg1", "usize", "usize(-1isize)"),
        (
            "i2i_isize_from_usize_max",
            "isize",
            "isize(18446744073709551615usize)",
        ),
    ] {
        push_shared_trap(&mut cases, name, expr, ty, TrapKind::Conversion);
    }

    // 5. Discarded traps (MUST still trap in CT, Body IR interpreter, and native O0/O2)
    for (name, expr, kind) in [
        (
            "discard_let_add_ov",
            "{ let _ = 127i8 + 1i8; 0i32 }",
            TrapKind::Overflow,
        ),
        (
            "discard_stmt_add_ov",
            "{ 127i8 + 1i8; 0i32 }",
            TrapKind::Overflow,
        ),
        (
            "discard_neg_min",
            "{ let _ = -(-128i8); 0i32 }",
            TrapKind::Overflow,
        ),
        (
            "discard_div_zero",
            "{ let _ = 1i32 / 0i32; 0i32 }",
            TrapKind::DivideByZero,
        ),
        (
            "discard_shift_oob",
            "{ let _ = 1i32 << 32i32; 0i32 }",
            TrapKind::Overflow,
        ),
        (
            "discard_f2i_frac",
            "{ let _ = i32(1.5f64); 0i32 }",
            TrapKind::Conversion,
        ),
    ] {
        push_shared_trap(&mut cases, name, expr, "i32", kind);
    }

    cases
}

#[test]
fn numeric_shared_ct_interp_native_correspondence_matrix() {
    use std::fmt::Write as _;

    let dir = temp_dir("shared_ct_interp_native");
    let cases = build_shared_scalar_cases();

    let mut value_cases = Vec::new();
    let mut trap_cases = Vec::new();
    for case in &cases {
        match &case.expect {
            SharedExpect::Trap { .. } => trap_cases.push(case),
            _ => value_cases.push(case),
        }
    }
    assert!(
        !value_cases.is_empty() && !trap_cases.is_empty(),
        "shared correspondence matrix must contain both value and trap cases"
    );

    // 1. Body IR interpreter (`zil-interp`): verify ALL value + trap cases in one verified module.
    let mut interp_src = String::new();
    for (idx, case) in cases.iter().enumerate() {
        let ret_ty = match &case.expect {
            SharedExpect::Int { zil_ty, .. } => *zil_ty,
            SharedExpect::Bool(_) => "bool",
            SharedExpect::F32Bits(_) => "f32",
            SharedExpect::F64Bits(_) => "f64",
            SharedExpect::Trap { zil_ty, .. } => *zil_ty,
        };
        let _ = writeln!(
            interp_src,
            "fn shared_case_{idx}() -> {ret_ty} {{ return {}; }}",
            case.expr
        );
    }
    let verified = compile_verified_for_interp(&interp_src);
    let mut interp_value_count = 0usize;
    let mut interp_trap_count = 0usize;
    for (idx, case) in cases.iter().enumerate() {
        let fn_name = format!("shared_case_{idx}");
        let res = eval_verified_fn(&verified, &fn_name);
        match &case.expect {
            SharedExpect::Int { ty, bits, .. } => {
                assert_eq!(
                    res,
                    Ok(zil_interp::Value::Int {
                        ty: *ty,
                        bits: *bits,
                    }),
                    "interp mismatch on value case `{}` ({})",
                    case.name,
                    case.expr
                );
                interp_value_count += 1;
            }
            SharedExpect::Bool(b) => {
                assert_eq!(
                    res,
                    Ok(zil_interp::Value::Bool(*b)),
                    "interp mismatch on bool case `{}` ({})",
                    case.name,
                    case.expr
                );
                interp_value_count += 1;
            }
            SharedExpect::F32Bits(bits) => {
                assert_eq!(
                    res,
                    Ok(zil_interp::Value::Float {
                        ty: zil_ir::body::FloatTy::F32,
                        bits: u64::from(*bits),
                    }),
                    "interp mismatch on f32 case `{}` ({})",
                    case.name,
                    case.expr
                );
                interp_value_count += 1;
            }
            SharedExpect::F64Bits(bits) => {
                assert_eq!(
                    res,
                    Ok(zil_interp::Value::Float {
                        ty: zil_ir::body::FloatTy::F64,
                        bits: *bits,
                    }),
                    "interp mismatch on f64 case `{}` ({})",
                    case.name,
                    case.expr
                );
                interp_value_count += 1;
            }
            SharedExpect::Trap { kind, .. } => {
                assert!(
                    matches!(
                        res,
                        Err(zil_interp::EvalError::Trap { kind: got, .. }) if got == *kind
                    ),
                    "interp expected trap {:?} on `{}` ({}), got {:?}",
                    kind,
                    case.name,
                    case.expr,
                    res
                );
                interp_trap_count += 1;
            }
        }
    }

    // 2. CT `#(...)` + Native Dual-Backend (Clang O0/O2 + LLVM 23 API O0/O2) for ALL value cases.
    let mut val_src = String::from(HARNESS_EXTERN_DECLS);
    for (idx, case) in value_cases.iter().enumerate() {
        let ret_ty = match &case.expect {
            SharedExpect::Int { zil_ty, .. } => *zil_ty,
            SharedExpect::Bool(_) => "bool",
            SharedExpect::F32Bits(_) => "f32",
            SharedExpect::F64Bits(_) => "f64",
            SharedExpect::Trap { .. } => unreachable!(),
        };
        let _ = writeln!(
            val_src,
            "fn rt_val_{idx}() -> {ret_ty} {{ return {}; }}",
            case.expr
        );
    }
    val_src.push_str("pub fn main() -> i32 {\n    var passed: i32 = 0;\n");
    for (idx, case) in value_cases.iter().enumerate() {
        let code = (idx as i32) + 1;
        match &case.expect {
            SharedExpect::Int {
                zil_ty, zil_lit, ..
            } => {
                let _ = writeln!(
                    val_src,
                    "    {{ let ct_v: {zil_ty} = #({}); let rt_v: {zil_ty} = rt_val_{idx}(); if ct_v != {zil_lit} || rt_v != {zil_lit} {{ return {code}; }} passed = passed + 1; }}",
                    case.expr
                );
            }
            SharedExpect::Bool(b) => {
                let b_lit = if *b { "true" } else { "false" };
                let _ = writeln!(
                    val_src,
                    "    {{ let ct_v: bool = #({}); let rt_v: bool = rt_val_{idx}(); if ct_v != {b_lit} || rt_v != {b_lit} {{ return {code}; }} passed = passed + 1; }}",
                    case.expr
                );
            }
            SharedExpect::F32Bits(bits) => {
                let _ = writeln!(
                    val_src,
                    "    {{ let ct_v: f32 = #({}); let rt_v: f32 = rt_val_{idx}(); if zil_f32_to_bits(ct_v) != 0x{bits:08x}u32 || zil_f32_to_bits(rt_v) != 0x{bits:08x}u32 {{ return {code}; }} passed = passed + 1; }}",
                    case.expr
                );
            }
            SharedExpect::F64Bits(bits) => {
                let _ = writeln!(
                    val_src,
                    "    {{ let ct_v: f64 = #({}); let rt_v: f64 = rt_val_{idx}(); if zil_f64_to_bits(ct_v) != 0x{bits:016x}u64 || zil_f64_to_bits(rt_v) != 0x{bits:016x}u64 {{ return {code}; }} passed = passed + 1; }}",
                    case.expr
                );
            }
            SharedExpect::Trap { .. } => unreachable!(),
        }
    }
    val_src.push_str("    zil_out_i64(i64(passed));\n    return 0;\n}\n");

    let val_bins = build_dual_binaries(
        &dir,
        "shared_values",
        &val_src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );
    let expected_val_stdout = format!("I={}\n", value_cases.len());
    let mut native_value_counts: Vec<(&'static str, usize)> = Vec::new();
    for bin in &val_bins {
        let outcome = run_case(&bin.exe, 0, None, None);
        assert_exited_ok(
            &outcome,
            &expected_val_stdout,
            &format!("shared value matrix on {}", bin.label),
        );
        native_value_counts.push((bin.label, value_cases.len()));
    }
    let ct_value_count = value_cases.len();

    // 3. CT `#(...)` compile-time rejection for ALL trap cases.
    let mut ct_trap_count = 0usize;
    for (idx, case) in trap_cases.iter().enumerate() {
        let SharedExpect::Trap { zil_ty, .. } = case.expect else {
            unreachable!()
        };
        let src = format!(
            "fn main() -> i32 {{\n    let _x: {zil_ty} = #({});\n    return 0;\n}}\n",
            case.expr
        );
        let entry = dir.join(format!("ct_trap_{idx}_{}.zil", case.name));
        std::fs::write(&entry, &src).expect("write ct trap case");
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
            "CT evaluation MUST reject `{}` ({}: {}), but compiled cleanly",
            case.name,
            zil_ty,
            case.expr
        );
        assert!(
            !report.diagnostics.is_empty(),
            "CT trap rejection `{}` must emit a diagnostic",
            case.name
        );
        ct_trap_count += 1;
    }

    // 4. Native Dual-Backend (Clang O0/O2 + LLVM 23 API O0/O2) runtime abort for ALL trap cases.
    let mut trap_src = String::from(HARNESS_EXTERN_DECLS);
    trap_src.push_str("pub fn main() -> i32 {\n    let cid = zil_case_id();\n");
    for (idx, case) in trap_cases.iter().enumerate() {
        let SharedExpect::Trap { zil_ty, .. } = case.expect else {
            unreachable!()
        };
        let _ = writeln!(
            trap_src,
            "    if cid == {idx} {{ zil_mark(1); let _v: {zil_ty} = {}; zil_mark(2); return 0; }}",
            case.expr
        );
    }
    trap_src.push_str("    return 99;\n}\n");

    let trap_bins = build_dual_binaries(
        &dir,
        "shared_traps",
        &trap_src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );
    let mut native_trap_counts: Vec<(&'static str, usize)> = Vec::new();
    let mut observed_trap_codes = std::collections::BTreeSet::new();
    for bin in &trap_bins {
        let mut bin_traps = 0usize;
        for (idx, case) in trap_cases.iter().enumerate() {
            let outcome = run_case(&bin.exe, idx as i32, None, None);
            assert_trapped_abort(
                &outcome,
                "M=1\n",
                &format!(
                    "shared trap `{}` ({}) on {}",
                    case.name, case.expr, bin.label
                ),
            );
            observed_trap_codes.insert(format_observed_trap_code(&outcome));
            bin_traps += 1;
        }
        native_trap_counts.push((bin.label, bin_traps));
    }

    // 5. Explicit non-zero per-engine correspondence count assertions & report.
    let total_cases = cases.len();
    assert_eq!(ct_value_count, value_cases.len());
    assert_eq!(ct_trap_count, trap_cases.len());
    assert_eq!(ct_value_count + ct_trap_count, total_cases);
    assert_eq!(interp_value_count, value_cases.len());
    assert_eq!(interp_trap_count, trap_cases.len());
    assert_eq!(interp_value_count + interp_trap_count, total_cases);
    assert_eq!(native_value_counts.len(), dual_configs().len());
    assert_eq!(native_trap_counts.len(), dual_configs().len());
    assert!(
        !observed_trap_codes.is_empty(),
        "must observe at least one runtime trap exit code/signal"
    );
    for ((lbl_v, nv), (lbl_t, nt)) in native_value_counts.iter().zip(native_trap_counts.iter()) {
        assert_eq!(lbl_v, lbl_t);
        assert_eq!(*nv, value_cases.len());
        assert_eq!(*nt, trap_cases.len());
        assert_eq!(*nv + *nt, total_cases);
    }

    let native_summary: Vec<String> = native_value_counts
        .iter()
        .zip(native_trap_counts.iter())
        .map(|((lbl, nv), (_, nt))| format!("{lbl}={}+{}={}", nv, nt, nv + nt))
        .collect();
    let trap_codes: Vec<String> = observed_trap_codes.into_iter().collect();
    println!(
        "[numeric-shared-matrix] total={} (values={}, traps={}) | ct={}+{}={} | interp={}+{}={} | native=[{}] | trap_codes=[{}]",
        total_cases,
        value_cases.len(),
        trap_cases.len(),
        ct_value_count,
        ct_trap_count,
        ct_value_count + ct_trap_count,
        interp_value_count,
        interp_trap_count,
        interp_value_count + interp_trap_count,
        native_summary.join(", "),
        trap_codes.join(", "),
    );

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
        assert_trapped_abort(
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
            assert_trapped_abort(
                &run_case(&bin.exe, 1, Some(dividend), Some("0")),
                "M=1\n",
                &format!("i8 {dividend} / 0 on {}", bin.label),
            );
            assert_trapped_abort(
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
        assert_trapped_abort(
            &run_case(&bin.exe, 0, Some("2147483647"), Some("1")),
            "M=1\n",
            &format!("discarded let _ = MAX + 1 on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 1, Some("2147483647"), Some("1")),
            "M=1\n",
            &format!("discarded stmt MAX + 1 on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 2, Some("-2147483648"), Some("0")),
            "M=1\n",
            &format!("discarded -MIN on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 3, Some("10"), Some("0")),
            "M=1\n",
            &format!("discarded 10 / 0 on {}", bin.label),
        );
        assert_trapped_abort(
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
        assert_trapped_abort(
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
        assert_trapped_abort(
            &run_case(&bin.exe, 1, Some(&f64_hex(1e40)), None),
            "M=1\n",
            &format!("f64->f32(1e40) on {}", bin.label),
        );
        assert_trapped_abort(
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
            assert_trapped_abort(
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
            assert_trapped_abort(
                &run_case(&bin.exe, 3, Some(&f64_hex(bad)), None),
                "M=1\n",
                &format!("i8({bad}) on {}", bin.label),
            );
        }

        // f64 -> i64: 2^63 MUST trap; -2^63 succeeds
        assert_trapped_abort(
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
        assert_trapped_abort(
            &run_case(&bin.exe, 5, Some(&f64_hex(18446744073709551616.0)), None),
            "M=1\n",
            &format!("u64(2^64) on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 5, Some(&f64_hex(-1.0)), None),
            "M=1\n",
            &format!("u64(-1.0) on {}", bin.label),
        );

        // f32 -> i32: NaN, 1.5, 2^31 MUST trap
        for bad in [f32::NAN, 1.5_f32, 2147483648.0_f32, f32::INFINITY] {
            assert_trapped_abort(
                &run_case(&bin.exe, 6, Some(&f32_hex(bad)), None),
                "M=1\n",
                &format!("i32({bad}f32) on {}", bin.label),
            );
        }

        // Int -> Int narrowing and sign traps
        assert_trapped_abort(
            &run_case(&bin.exe, 7, Some("128"), None),
            "M=1\n",
            &format!("i8(128i32) on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 7, Some("-129"), None),
            "M=1\n",
            &format!("i8(-129i32) on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 8, Some("-1"), None),
            "M=1\n",
            &format!("u8(-1i32) on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 8, Some("256"), None),
            "M=1\n",
            &format!("u8(256i32) on {}", bin.label),
        );
        assert_trapped_abort(
            &run_case(&bin.exe, 9, Some("-1"), None),
            "M=1\n",
            &format!("u64(-1i64) on {}", bin.label),
        );
        assert_trapped_abort(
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

#[test]
fn numeric_trap_criterion_rejects_normal_exit_and_hardware_div0_negative_controls() {
    // 1. Unit positive controls (Windows UCRT abort() codes and Unix SIGABRT).
    for win_abort_code in [3, 0xC000_0409u32 as i32, 0x4000_0015u32 as i32] {
        assert!(
            is_valid_windows_abort_exit_code(win_abort_code),
            "expected Windows UCRT abort code 0x{:08X} ({win_abort_code}) to be accepted",
            win_abort_code as u32
        );
        let outcome = NativeOutcome {
            success: false,
            code: Some(win_abort_code),
            signal: None,
            stdout: "M=1\n".to_string(),
        };
        assert!(
            validate_trapped_abort_for_platform(&outcome, "M=1\n", "win positive control", true)
                .is_ok(),
            "expected Ok(()) for Windows abort code 0x{:08X}",
            win_abort_code as u32
        );
    }

    let unix_sigabrt = NativeOutcome {
        success: false,
        code: None,
        signal: Some(6),
        stdout: "M=1\n".to_string(),
    };
    assert!(
        validate_trapped_abort_for_platform(&unix_sigabrt, "M=1\n", "unix SIGABRT positive", false)
            .is_ok()
    );

    // 2. Unit negative controls: normal exits and hardware CPU fault codes MUST be rejected.
    let rejected_win_codes: [(&str, i32); 9] = [
        ("exit(0)", 0),
        ("exit(1)", 1),
        ("exit(42)", 42),
        ("exit(99)", 99),
        ("STATUS_INTEGER_DIVIDE_BY_ZERO", 0xC000_0094u32 as i32),
        ("STATUS_INTEGER_OVERFLOW", 0xC000_0095u32 as i32),
        ("STATUS_ACCESS_VIOLATION", 0xC000_0005u32 as i32),
        ("STATUS_ILLEGAL_INSTRUCTION", 0xC000_001Du32 as i32),
        ("STATUS_PRIVILEGED_INSTRUCTION", 0xC000_0096u32 as i32),
    ];
    for (label, code) in rejected_win_codes {
        assert!(
            !is_valid_windows_abort_exit_code(code),
            "Windows abort criterion MUST reject {label} (0x{:08X})",
            code as u32
        );
        let outcome = NativeOutcome {
            success: code == 0,
            code: Some(code),
            signal: None,
            stdout: "M=1\n".to_string(),
        };
        assert!(
            validate_trapped_abort_for_platform(&outcome, "M=1\n", label, true).is_err(),
            "Windows trap validator MUST reject {label}"
        );
        assert!(
            validate_trapped_abort_for_platform(&outcome, "M=1\n", label, false).is_err(),
            "Unix trap validator MUST reject non-SIGABRT {label}"
        );
    }

    // Windows None exit code MUST be rejected.
    let win_none_code = NativeOutcome {
        success: false,
        code: None,
        signal: None,
        stdout: "M=1\n".to_string(),
    };
    assert!(
        validate_trapped_abort_for_platform(&win_none_code, "M=1\n", "win code=None", true)
            .is_err()
    );

    // Unix hardware fault signals (SIGFPE=8, SIGSEGV=11, SIGILL=4) MUST be rejected.
    for (label, sig) in [("SIGFPE", 8), ("SIGSEGV", 11), ("SIGILL", 4)] {
        let outcome = NativeOutcome {
            success: false,
            code: None,
            signal: Some(sig),
            stdout: "M=1\n".to_string(),
        };
        assert!(
            validate_trapped_abort_for_platform(&outcome, "M=1\n", label, false).is_err(),
            "Unix trap validator MUST reject {label} ({sig})"
        );
    }

    // Missing marker, extra post-trap marker, and empty expected marker MUST be rejected.
    for is_windows in [true, false] {
        let valid_status = |stdout: &str| NativeOutcome {
            success: false,
            code: if is_windows { Some(3) } else { None },
            signal: if is_windows { None } else { Some(6) },
            stdout: stdout.to_string(),
        };
        assert!(
            validate_trapped_abort_for_platform(
                &valid_status(""),
                "M=1\n",
                "missing pre-trap marker",
                is_windows,
            )
            .is_err()
        );
        assert!(
            validate_trapped_abort_for_platform(
                &valid_status("M=1\nM=2\n"),
                "M=1\n",
                "extra post-trap marker",
                is_windows,
            )
            .is_err()
        );
        assert!(
            validate_trapped_abort_for_platform(
                &valid_status("M=1\n"),
                "",
                "empty expected marker",
                is_windows,
            )
            .is_err()
        );
    }

    // 3. Real compiled executable negative controls across all dual_configs() (Clang + LLVM API, O0/O2).
    let dir = temp_dir("trap_neg_controls");
    let src = format!(
        r#"{HARNESS_EXTERN_DECLS}
extern "C" fn __zil_neg_exit42();
extern "C" fn __zil_neg_hw_div0();

fn zil_neg_exit42() {{ trust {{ __zil_neg_exit42(); }} }}
fn zil_neg_hw_div0() {{ trust {{ __zil_neg_hw_div0(); }} }}

pub fn main() -> i32 {{
    let cid = zil_case_id();
    if cid == 0 {{
        let i32_max = i32(zil_arg_i64(0));
        zil_mark(1);
        let _ = i32_max + 1i32;
        zil_mark(2);
        return 0;
    }} else if cid == 1 {{
        zil_mark(1);
        zil_neg_exit42();
        zil_mark(2);
        return 0;
    }} else if cid == 2 {{
        zil_mark(1);
        zil_neg_hw_div0();
        zil_mark(2);
        return 0;
    }}
    return 99;
}}
"#
    );

    let binaries = build_dual_binaries(
        &dir,
        "trap_neg_controls",
        &src,
        true,
        CodegenOptions { units: 1, jobs: 1 },
    );
    assert_eq!(binaries.len(), dual_configs().len());

    for bin in &binaries {
        // Case 0 (positive control): checked overflow abort() MUST pass validation.
        let pos = run_case(&bin.exe, 0, Some("2147483647"), None);
        let pos_res = validate_trapped_abort_for_platform(
            &pos,
            "M=1\n",
            &format!("positive overflow abort on {}", bin.label),
            cfg!(windows),
        );
        assert!(
            pos_res.is_ok(),
            "positive overflow control MUST pass on {}: {pos_res:?} ({pos:?})",
            bin.label
        );

        // Case 1 (negative control 1): normal exit(42) after M=1 MUST be rejected!
        let neg_exit42 = run_case(&bin.exe, 1, None, None);
        assert_eq!(
            neg_exit42.stdout, "M=1\n",
            "exit(42) negative control must emit M=1 before exiting on {}",
            bin.label
        );
        assert_eq!(
            neg_exit42.code,
            Some(42),
            "exit(42) negative control must exit with code 42 on {}",
            bin.label
        );
        let neg_exit42_res = validate_trapped_abort_for_platform(
            &neg_exit42,
            "M=1\n",
            &format!("negative control exit(42) on {}", bin.label),
            cfg!(windows),
        );
        assert!(
            neg_exit42_res.is_err(),
            "trap validator MUST reject real exit(42) on {}, got Ok(()) for {neg_exit42:?}",
            bin.label
        );

        // Case 2 (negative control 2): hardware divide-by-zero fault after M=1 MUST be rejected!
        let neg_hw_div0 = run_case(&bin.exe, 2, None, None);
        assert_eq!(
            neg_hw_div0.stdout, "M=1\n",
            "hw_div0 negative control must emit M=1 before faulting on {}",
            bin.label
        );
        assert!(
            !neg_hw_div0.success,
            "hw_div0 negative control must terminate abnormally on {}",
            bin.label
        );
        #[cfg(unix)]
        assert_eq!(
            neg_hw_div0.signal,
            Some(8),
            "Unix hw_div0 negative control must raise SIGFPE (8) on {}, got {neg_hw_div0:?}",
            bin.label
        );
        #[cfg(windows)]
        assert_eq!(
            neg_hw_div0.code,
            Some(0xC000_0094u32 as i32),
            "Windows hw_div0 negative control must exit with STATUS_INTEGER_DIVIDE_BY_ZERO (0xC0000094) on {}, got {neg_hw_div0:?}",
            bin.label
        );
        let neg_hw_div0_res = validate_trapped_abort_for_platform(
            &neg_hw_div0,
            "M=1\n",
            &format!("negative control hw_div0 on {}", bin.label),
            cfg!(windows),
        );
        assert!(
            neg_hw_div0_res.is_err(),
            "trap validator MUST reject real hardware div0 fault on {}, got Ok(()) for {neg_hw_div0:?}",
            bin.label
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
