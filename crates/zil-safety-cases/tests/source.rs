//! Source family: whole programs through typeck → solve → check.
//!
//! Expectations come from the language contract (`spec/source-lowering.md`,
//! `_zil_design.md`) and are written by hand. Positive cases must be
//! admitted by the checker; negative cases must be rejected by typeck with
//! the stated diagnostic code. No case inspects typeck internals.

use zil_safety_cases::*;

fn admit(src: &str) {
    let lowered = match zil_typeck::lower_source("case.zil", src) {
        Ok(l) => l,
        Err(diags) => panic!(
            "typeck rejected a valid program:\n{}",
            diags
                .iter()
                .map(|d| format!("  {} {}", d.code, d.message))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    };
    match verdict(lowered.module) {
        Verdict::Accepted => {}
        other => panic!("pipeline rejected a valid program: {other:?}"),
    }
}

/// Typeck admits the program; the kernel must refuse it for `reason`.
fn unsafe_program(src: &str, reason: &str) {
    let lowered = match zil_typeck::lower_source("case.zil", src) {
        Ok(l) => l,
        Err(diags) => panic!(
            "typeck rejected a program meant for the kernel: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        ),
    };
    let verdict = verdict(lowered.module);
    let text = format!("{verdict:?}");
    assert!(
        !matches!(verdict, Verdict::Accepted) && text.contains(reason),
        "expected a {reason} rejection, got {text}"
    );
}

fn reject(src: &str, code: &str) {
    match zil_typeck::lower_source("case.zil", src) {
        Ok(_) => panic!("typeck admitted an invalid program (expected {code})"),
        Err(diags) => assert!(
            diags.iter().any(|d| d.code == code),
            "expected {code}, got {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        ),
    }
}

#[test]
fn scalar_arithmetic_and_comparison() {
    admit(
        r#"fn f(x:i32, y:i32)->i32 {
let s = x + y;
if s > 10 && !(x == y) {return s * 2;}
return s - 1;
}"#,
    );
}

#[test]
fn records_and_fields() {
    admit(
        r#"struct P { x:i32, y:u32, }
fn f()->u32 {
let x = 3;
let p = P{x, y:4};
if p.x != 3 {return 0;}
return p.y;
}"#,
    );
}

#[test]
fn two_variant_match() {
    admit(
        r#"enum E { A(i32), B(u32), }
fn f(e:E)->i32 {
var r:i32 = 0;
e match {E.A(x)=>{r=x;},E.B(y)=>{r=1;}};
return r;
}"#,
    );
}

#[test]
fn three_variant_match_narrows_otherwise() {
    // The last arm is reached through `otherwise`; the kernel must narrow
    // the remaining tag to that one variant before its field is projected.
    admit(
        r#"enum C { Small(i8), Wide(u32), Native(isize), }
fn f(v:C)->u32 {
var s:u32 = 0;
v match {C.Small(x)=>{s=u32(x);},C.Wide(x)=>{s=x;},C.Native(x)=>{s=u32(x);}};
return s;
}"#,
    );
}

#[test]
fn nested_patterns_and_wildcards() {
    admit(
        r#"enum O { Some(i32), None, }
fn f(p:(O, bool))->i32 {
var r = 0;
p match {(O.Some(x), true)=>{r=x;},(O.Some(_), false)=>{r=1;},(O.None(), _)=>{r=2;}};
return r;
}"#,
    );
}

#[test]
fn literal_and_bool_match() {
    admit(
        r#"fn f(x:i32, b:bool)->i32 {
var r = 0;
x match {0=>{r=10;},1=>{r=11;},_=>{r=12;}};
b match {true=>{r=r+1;},false=>{r=r+2;}};
return r;
}"#,
    );
}

#[test]
fn loops_and_compound_assignment() {
    admit(
        r#"fn f(n:u32)->u32 {
var i:u32 = 0;
var acc:u32 = 0;
while i < n {acc += i;
 i += 1;}
loop {if acc > 100 {break;}
 acc *= 2;}
return acc;
}"#,
    );
}

#[test]
fn generic_identity_is_monomorphised() {
    admit(
        r#"fn identity<T:Copy>(x:T)->T {return x;}
fn f()->i32 {
let a = identity(3i8);
let b = identity(4u32);
if a != 3i8 || b != 4u32 {return 1;}
return identity(0);
}"#,
    );
}

#[test]
fn unsigned_index_and_conversions() {
    admit(
        r#"fn f()->i16 {
let values:[i16;3] = [-32768i16, 42i16, 32767i16];
let index:u32 = 1;
let x = values[index];
if i8(f64(42u32)) != 42i8 {return 0;}
return x;
}"#,
    );
}

#[test]
fn minimum_signed_literals_fold() {
    admit(
        r#"fn f()->isize {
let a:i8 = -128;
let d:isize = -9223372036854775808;
if a != -128i8 {return 0;}
return d;
}"#,
    );
}

#[test]
fn nonexhaustive_match_is_rejected() {
    reject(
        r#"enum E { A, B, C, }
fn f(e:E)->i32 {
var r = 0;
e match {E.A()=>{r=1;},E.B()=>{r=2;}};
return r;
}"#,
        "E-MATCH-NONEXHAUSTIVE",
    );
}

#[test]
fn assignment_to_let_is_rejected() {
    reject(
        r#"fn f()->i32 {
 let x = 1;
 x = 2;
 return x;
 }"#,
        "E-ASSIGN-IMMUTABLE",
    );
}

#[test]
fn type_mismatch_is_rejected() {
    reject(
        r#"fn f()->i32 {
 let x:u32 = 1;
 return x;
 }"#,
        "E-TYPE-MISMATCH",
    );
}

#[test]
fn literal_out_of_range_is_rejected() {
    reject(
        r#"fn f()->i8 {
 return 128i8;
 }"#,
        "E-LITERAL-RANGE",
    );
    reject(
        r#"fn f()->f32 {
 return 1e39f32;
 }"#,
        "E-LITERAL-RANGE",
    );
}

#[test]
fn missing_return_is_rejected() {
    reject(
        r#"fn f(b:bool)->i32 {
 if b {return 1;}
 }"#,
        "E-MISSING-RETURN",
    );
}

/// `tests/integers/complete-domains.zil` without its two compile-time
/// evaluation lines (CT is a separate stage).
#[test]
fn complete_domains_without_ct() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/integers/complete-domains.zil"
    );
    let text = std::fs::read_to_string(path).expect("fixture");
    let filtered: String = text
        .lines()
        .filter(|line| !line.contains("#(") && !line.contains("ct.") && !line.contains("pure."))
        .map(|line| format!("{line}\n"))
        .collect();
    admit(&filtered);
}

// ---- addresses -----------------------------------------------------------

const POINT: &str = r#"struct P { x:i32, y:i32, }
fn bump(p:P~) {p.x += 1;}
fn read(p:P^)->i32 {return p.x;}
"#;

#[test]
fn exclusive_address_parameters_write_through() {
    admit(&format!(
        "{POINT}fn f()->i32 {{\n var p = P{{x:1, y:2}};\n bump(p~);\n bump(p~);\n return p.x;\n }}"
    ));
}

#[test]
fn an_exclusive_address_is_reborrowed_at_each_call() {
    admit(&format!(
        "{POINT}fn g(r:P~)->i32 {{\n bump(r);\n bump(r);\n return r.x;\n }}"
    ));
}

#[test]
fn an_exclusive_address_coerces_to_a_shared_one() {
    admit(&format!("{POINT}fn h(r:P~)->i32 {{\n return read(r);\n }}"));
}

#[test]
fn shared_addresses_index_arrays() {
    admit(
        r#"fn sum(a:[i32;3]^)->i32 {return a[0] + a[1] + a[2];}
fn f()->i32 {
 let v = [1, 2, 3];
 return sum(v^) + sum(v^);
 }"#,
    );
}

#[test]
fn explicit_dereference_reads_and_writes() {
    admit(
        r#"fn f()->i32 {
 var x = 1;
 let r = x~;
 r.* = r.* + 1;
 return x;
 }"#,
    );
}

#[test]
fn borrowing_a_value_materialises_a_temporary() {
    admit(
        r#"fn f()->i32 {
 let r = (1 + 2)^;
 return r.*;
 }"#,
    );
}

#[test]
fn returning_the_address_of_a_local_is_unsafe() {
    unsafe_program(
        r#"fn bad()->i32^ {
 let x = 1;
 return x^;
 }"#,
        // The scope exit ends `x`'s storage while the returned loan is
        // still live; that conflict comes before the return itself.
        "LoanConflict",
    );
}

#[test]
fn reading_while_an_exclusive_address_is_live_is_unsafe() {
    unsafe_program(
        r#"fn f()->i32 {
 var x = 1;
 let a = x~;
 let b = x^;
 a.* = 2;
 return b.*;
 }"#,
        "LoanConflict",
    );
}

#[test]
fn a_moved_exclusive_address_cannot_be_used() {
    unsafe_program(
        r#"fn f()->i32 {
 var x = 1;
 let a = x~;
 let b = a;
 a.* = 2;
 return b.*;
 }"#,
        "Uninit",
    );
}

#[test]
fn exclusive_borrow_of_a_let_binding_is_rejected() {
    reject(
        r#"fn f()->i32 {
 let x = 1;
 let r = x~;
 return r.*;
 }"#,
        "E-ASSIGN-IMMUTABLE",
    );
}

#[test]
fn writing_through_a_shared_address_is_rejected() {
    reject(
        &format!("{POINT}fn w(p:P^) {{p.x = 3;}}"),
        "E-ASSIGN-IMMUTABLE",
    );
}

// ---- resources, packages, give, Drop, extern C, error unions --------------

#[test]
fn owned_option_session_fixture_is_admitted_end_to_end() {
    let text = include_str!("../../../tests/fixtures/ownership/owned-option-session.zil");
    admit(text);
}

#[test]
fn conditional_give_uses_drop_flag_and_is_admitted() {
    admit(
        r#"struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) {} }
fn consume(m: Mark) {}
fn f(c: bool) {
let m = Mark { code: 1 };
if c { consume(m); }
}"#,
    );
}

#[test]
fn conditional_give_of_parameter_is_admitted() {
    admit(
        r#"struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) {} }
fn consume(m: Mark) {}
fn f(m: Mark, c: bool) {
if c { consume(m); }
}"#,
    );
}

#[test]
fn using_a_resource_after_give_is_unsafe() {
    unsafe_program(
        r#"struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) {} }
fn consume(m: Mark) {}
fn f() {
let m = Mark { code: 1 };
consume(m);
consume(m);
}"#,
        "UseOfUninit",
    );
}

#[test]
fn giving_a_descriptor_is_rejected() {
    unsafe_program(
        r#"struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) {} }
fn consume(m: Mark) {}
fn f(m: Mark^) { consume(m.*); }"#,
        "MoveFromBorrowed",
    );
}

#[test]
fn extern_c_without_unsafe_is_rejected() {
    reject(
        r#"extern "C" fn putchar(code: i32) -> i32;
fn f() { putchar(65); }"#,
        "E-FFI-UNSAFE",
    );
}

#[test]
fn duplicate_impl_drop_is_rejected() {
    reject(
        r#"struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) {} }
impl Drop for Mark { fn drop(self~) {} }"#,
        "E-DROP-DUPLICATE",
    );
}

#[test]
fn error_union_try_propagates_and_matches_arms() {
    admit(
        r#"fn fail_or(ok: bool) -> i32!() {
if ok { return 42; }
return .err(());
}
fn caller(ok: bool) -> i32!() {
let v = fail_or(ok)!;
return v + 1;
}
fn inspect(ok: bool) -> i32 {
caller(ok) match {
.ok(x) => { return x; }
.err(_) => { return -1; }
};
}"#,
    );
}

#[test]
fn bare_error_union_injection_is_rejected() {
    admit(r#"fn ok_same() -> i32!i32 { return 7; }"#);
    reject(
        r#"enum Err { Boom }
fn bad() -> i32!Err { return Err.Boom; }"#,
        "E-ERROR-INJECTION",
    );
}

#[test]
fn try_outside_error_union_return_is_rejected() {
    reject(
        r#"fn fail_or() -> i32!() { return .err(()); }
fn bad() -> i32 { return fail_or()!; }"#,
        "E-TRY-RETURN-TYPE",
    );
}

// ---- compile-time evaluation (decision A2: verified body IR + zil-interp) --

struct InterpCt;

fn value_to_ct(v: zil_interp::Value) -> Result<zil_typeck::CtValue, &'static str> {
    use zil_interp::Value;
    use zil_typeck::CtValue;
    Ok(match v {
        Value::Unit => CtValue::Unit,
        Value::Bool(b) => CtValue::Bool(b),
        Value::Int { ty, bits } => CtValue::Int { ty, bits },
        Value::Float { ty, bits } => CtValue::Float { ty, bits },
        Value::Aggregate {
            variant, fields, ..
        } => CtValue::Aggregate {
            variant,
            fields: fields
                .into_iter()
                .map(value_to_ct)
                .collect::<Result<Vec<_>, _>>()?,
        },
        Value::ErrorUnion { ok, payload, .. } => CtValue::ErrorUnion {
            ok,
            payload: Box::new(value_to_ct(*payload)?),
        },
        Value::FnRef(_) => return Err("function value cannot cross CT boundary"),
    })
}

impl zil_typeck::ConstEvaluator for InterpCt {
    fn eval(
        &mut self,
        module: zil_ir::body::Module,
        entry: zil_ir::body::FnId,
        span: zil_base::Span,
    ) -> Result<zil_typeck::CtValue, zil_base::Diagnostic> {
        let cert = zil_solve::solve_module(&module, Budget { steps: STEPS }).map_err(|e| {
            zil_base::Diagnostic::error(
                zil_base::Phase::Ct,
                "E-CT-SAFETY",
                Some(span),
                format!("compile-time expression failed safety check: {e:?}"),
            )
        })?;
        let verified = zil_check::check_module(module, &cert, CheckBudget { steps: STEPS })
            .map_err(|e| {
                zil_base::Diagnostic::error(
                    zil_base::Phase::Ct,
                    "E-CT-SAFETY",
                    Some(span),
                    format!("compile-time expression failed certificate check: {e:?}"),
                )
            })?;
        let budget = zil_interp::EvalBudget {
            steps: 100_000,
            call_depth: 64,
        };
        let val =
            zil_interp::evaluate(&verified, entry, Vec::new(), budget).map_err(|e| match e {
                zil_interp::EvalError::ResourceLimit { .. } => {
                    zil_base::Diagnostic::limit(zil_base::Phase::Ct, "CT budget", Some(span))
                }
                other => zil_base::Diagnostic::error(
                    zil_base::Phase::Ct,
                    "E-CT-EVAL",
                    Some(span),
                    format!("compile-time evaluation failed: {other:?}"),
                ),
            })?;
        value_to_ct(val).map_err(|msg| {
            zil_base::Diagnostic::error(zil_base::Phase::Ct, "E-CT-EVAL", Some(span), msg)
        })
    }
}

#[test]
fn complete_domains_full_with_ct_evaluates_to_zero() {
    let text = include_str!("../../../tests/integers/complete-domains.zil");
    let mut ct = InterpCt;
    let lowered = zil_typeck::lower_source_with_ct("complete-domains.zil", text, Some(&mut ct))
        .expect("full complete-domains.zil should lower with CT");
    let result_id = lowered
        .roots
        .iter()
        .find(|(n, _)| n == "result")
        .map(|(_, id)| *id)
        .expect("result function");
    let cert = solve(&lowered.module);
    let verified = zil_check::check_module(lowered.module, &cert, CheckBudget { steps: STEPS })
        .expect("complete-domains.zil must pass checker");
    let out = zil_interp::evaluate(
        &verified,
        result_id,
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 100_000,
            call_depth: 64,
        },
    )
    .expect("complete-domains.zil result() must execute cleanly");
    assert_eq!(
        out,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 0,
        }
    );
}

#[test]
fn ct_eval_cannot_capture_runtime_local() {
    let mut ct = InterpCt;
    let err = zil_typeck::lower_source_with_ct(
        "ct_local.zil",
        r#"fn f(x: i32) -> i32 { return #(x + 1); }"#,
        Some(&mut ct),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code == "E-NAME-UNRESOLVED"),
        "expected E-NAME-UNRESOLVED, got {err:?}"
    );
}

#[test]
fn ct_eval_trap_is_rejected_at_compile_time() {
    let mut ct = InterpCt;
    let err = zil_typeck::lower_source_with_ct(
        "ct_trap.zil",
        r#"fn f() -> i8 { return #(127i8 + 1i8); }"#,
        Some(&mut ct),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL, got {err:?}"
    );
}

// ---- multi-module imports, visibility, function pointers -------------------

#[test]
fn multi_module_stream_support_modules_are_admitted() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "io",
                include_str!("../../../examples/mainline/stream/io.zil"),
            ),
            (
                "model",
                include_str!("../../../examples/mainline/stream/model.zil"),
            ),
            (
                "tokens",
                include_str!("../../../examples/mainline/stream/tokens.zil"),
            ),
            (
                "transform",
                include_str!("../../../examples/mainline/stream/transform.zil"),
            ),
        ],
        None,
    )
    .expect("stream support modules lower");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn private_item_in_imported_module_is_not_visible() {
    let err = zil_typeck::lower_sources(
        &[
            (
                "helper",
                r#"fn secret() -> i32 { return 1; }
pub fn ok() -> i32 { return 2; }"#,
            ),
            (
                "main",
                r#"import helper;
fn main() -> i32 { return helper.secret(); }"#,
            ),
        ],
        None,
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code == "E-VISIBILITY"
            && d.related
                .iter()
                .any(|r| r.role == zil_base::DiagnosticRole::DefinedHere)),
        "expected E-VISIBILITY with DefinedHere, got {err:?}"
    );
}

#[test]
fn function_pointer_array_and_indirect_call_execute_in_interp() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "transform",
                r#"pub fn double(v: i32) -> i32 => v * 2;
pub fn offset(v: i32) -> i32 => v + 11;"#,
            ),
            (
                "main",
                r#"import transform;
fn run(i: i32, x: i32) -> i32 {
let cbs: [fn(i32) -> i32; 2] = [transform.double, transform.offset];
let f = cbs[i % 2];
return f(x);
}"#,
            ),
        ],
        None,
    )
    .expect("fn ptr program lowers");
    let run_id = lowered
        .roots
        .iter()
        .find(|(n, _)| n == "main.run")
        .map(|(_, id)| *id)
        .expect("main.run");
    let cert = solve(&lowered.module);
    let verified = zil_check::check_module(lowered.module, &cert, CheckBudget { steps: STEPS })
        .expect("verified");
    let budget = zil_interp::EvalBudget {
        steps: 10_000,
        call_depth: 16,
    };
    let r0 = zil_interp::evaluate(
        &verified,
        run_id,
        vec![
            zil_interp::Value::Int {
                ty: zil_ir::body::IntTy::I32,
                bits: 0,
            },
            zil_interp::Value::Int {
                ty: zil_ir::body::IntTy::I32,
                bits: 21,
            },
        ],
        budget,
    )
    .expect("run(0, 21)");
    assert_eq!(
        r0,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 42,
        }
    );
    let r1 = zil_interp::evaluate(
        &verified,
        run_id,
        vec![
            zil_interp::Value::Int {
                ty: zil_ir::body::IntTy::I32,
                bits: 1,
            },
            zil_interp::Value::Int {
                ty: zil_ir::body::IntTy::I32,
                bits: 21,
            },
        ],
        budget,
    )
    .expect("run(1, 21)");
    assert_eq!(
        r1,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 32,
        }
    );
}

// ---- closures (Fn / FnMut) and full examples/mainline/stream ---------------

#[test]
fn full_mainline_stream_example_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "io",
                include_str!("../../../examples/mainline/stream/io.zil"),
            ),
            (
                "model",
                include_str!("../../../examples/mainline/stream/model.zil"),
            ),
            (
                "tokens",
                include_str!("../../../examples/mainline/stream/tokens.zil"),
            ),
            (
                "transform",
                include_str!("../../../examples/mainline/stream/transform.zil"),
            ),
            (
                "main",
                include_str!("../../../examples/mainline/stream/main.zil"),
            ),
        ],
        None,
    )
    .expect("full mainline/stream example lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn fn_mut_closure_mutating_captured_local_executes_in_interp() {
    let lowered = zil_typeck::lower_source(
        "closure_mut.zil",
        r#"fn run() -> i32 {
var total: i32 = 10;
let scale: i32 = 3;
var add = (x: i32) => {
total += x * scale;
};
add(4);
add(5);
return total;
}"#,
    )
    .expect("closure lowers");
    let run_id = lowered
        .roots
        .iter()
        .find(|(n, _)| n == "run")
        .map(|(_, id)| *id)
        .expect("run");
    let cert = solve(&lowered.module);
    let verified = zil_check::check_module(lowered.module, &cert, CheckBudget { steps: STEPS })
        .expect("verified");
    let out = zil_interp::evaluate(
        &verified,
        run_id,
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 10_000,
            call_depth: 16,
        },
    )
    .expect("executes");
    assert_eq!(
        out,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 37,
        }
    );
}

// ---- traits, impl Trait, StoreElement and draft_foundations ----------------

#[test]
fn full_mainline_draft_foundations_example_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "api",
                include_str!("../../../examples/mainline/draft_foundations/api.zil"),
            ),
            (
                "model",
                include_str!("../../../examples/mainline/draft_foundations/model.zil"),
            ),
            (
                "operations",
                include_str!("../../../examples/mainline/draft_foundations/operations.zil"),
            ),
            (
                "usecase",
                include_str!("../../../examples/mainline/draft_foundations/usecase.zil"),
            ),
            (
                "main",
                include_str!("../../../examples/mainline/draft_foundations/main.zil"),
            ),
        ],
        None,
    )
    .expect("draft_foundations lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn missing_trait_impl_for_generic_bound_is_rejected() {
    reject(
        r#"trait Make { fn make() -> Self; }
struct A { x: i32, }
fn build<T: Make>() -> T { return T.make(); }
fn main() -> i32 { let a = build.<A>(); return a.x; }"#,
        "E-GENERIC-ARGUMENT",
    );
}

// ---- generic Fn/FnMut bounds, impl FnMut return, slices & generic-callbacks -

#[test]
fn full_mainline_generic_callbacks_example_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "helpers",
                include_str!("../../../examples/mainline/generic-callbacks/helpers.zil"),
            ),
            (
                "factory",
                include_str!("../../../examples/mainline/generic-callbacks/factory.zil"),
            ),
            (
                "portable",
                include_str!("../../../examples/mainline/generic-callbacks/portable.zil"),
            ),
            (
                "main",
                include_str!("../../../examples/mainline/generic-callbacks/main.zil"),
            ),
        ],
        None,
    )
    .expect("generic-callbacks lowers");
    let check_id = lowered
        .roots
        .iter()
        .find(|(n, _)| n == "portable.check")
        .map(|(_, id)| *id)
        .expect("portable.check");
    let cert = solve(&lowered.module);
    let verified = zil_check::check_module(lowered.module, &cert, CheckBudget { steps: STEPS })
        .expect("generic-callbacks must pass checker");
    let out = zil_interp::evaluate(
        &verified,
        check_id,
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 100_000,
            call_depth: 64,
        },
    )
    .expect("portable.check() executes cleanly");
    assert_eq!(
        out,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: 0,
        }
    );
}

// ---- state-replacement (generic structs, partial move + refill, ! unwind) --

#[test]
fn full_mainline_state_replacement_example_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "portable",
                include_str!("../../../examples/mainline/state-replacement/portable.zil"),
            ),
            (
                "store_helpers",
                include_str!("../../../examples/mainline/state-replacement/store_helpers.zil"),
            ),
            (
                "factory",
                include_str!("../../../examples/mainline/state-replacement/factory.zil"),
            ),
            (
                "state",
                include_str!("../../../examples/mainline/state-replacement/state.zil"),
            ),
            (
                "main",
                include_str!("../../../examples/mainline/state-replacement/main.zil"),
            ),
        ],
        None,
    )
    .expect("state-replacement lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

// ---- buffered-io (extern raw ptr, StaticUtf, Option<T>, partial move drop) -

#[test]
fn buffered_io_short_io_fixture_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            ("std.io", include_str!("../../../lib/std/io.zil")),
            (
                "std.buffered_io",
                include_str!("../../../lib/std/buffered_io.zil"),
            ),
            (
                "main",
                include_str!("../../../tests/fixtures/buffered-io/short_io.zil"),
            ),
        ],
        None,
    )
    .expect("buffered-io short_io lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

// ---- generic ?Linear cleanup negative tests (spec/scope.md §5.2) -----------

#[test]
fn generic_maybe_linear_overwrite_is_rejected() {
    unsafe_program(
        r#"struct Lin { id: i32, }
impl Linear for Lin { fn abandon(self) {} }
struct Boxed<T: ?Linear> { val: T, }
fn overwrite<T: ?Linear>(b: Boxed<T>, next: T) -> Boxed<T> {
var cur = b;
cur.val = next;
return cur;
}
fn consume_lin(x: Lin) { let Lin { id: _ } = x; }
fn main() -> i32 {
let b = overwrite(Boxed { val: Lin { id: 1 } }, Lin { id: 2 });
consume_lin(b.val);
return 0;
}"#,
        "linear",
    );
}

#[test]
fn generic_maybe_linear_implicit_drop_is_rejected() {
    unsafe_program(
        r#"struct Lin { id: i32, }
impl Linear for Lin { fn abandon(self) {} }
fn discard<T: ?Linear>(x: T) {
let _ = x;
}
fn main() -> i32 {
discard(Lin { id: 1 });
return 0;
}"#,
        "linear",
    );
}

// ---- owning-hash-collections (lifetimes, method-syntax trait calls) --------

#[test]
fn owning_hash_collections_replacement_recovery_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            (
                "std.owning_entries",
                include_str!("../../../lib/std/owning_entries.zil"),
            ),
            (
                "std.owning_map",
                include_str!("../../../lib/std/owning_map.zil"),
            ),
            (
                "std.owning_hash_map",
                include_str!("../../../lib/std/owning_hash_map.zil"),
            ),
            (
                "std.owning_hash_set",
                include_str!("../../../lib/std/owning_hash_set.zil"),
            ),
            (
                "main",
                include_str!(
                    "../../../tests/fixtures/owning-hash-collections/replacement-recovery.zil"
                ),
            ),
        ],
        None,
    )
    .expect("owning-hash-collections replacement-recovery lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

// ---- iterator-adapters (associated types, generic trait impls, Optional) ---

#[test]
fn iterator_adapters_owning_pipeline_is_admitted_end_to_end() {
    let lowered = zil_typeck::lower_sources(
        &[
            ("std.cmp", include_str!("../../../lib/std/cmp.zil")),
            ("std.iter", include_str!("../../../lib/std/iter.zil")),
            (
                "main",
                include_str!(
                    "../../../tests/language-readiness/iterator-adapters/owning-pipeline.zil"
                ),
            ),
        ],
        None,
    )
    .expect("iterator-adapters owning-pipeline lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

// ---- dynamic-dispatch (dyn Trait, OwnedDyn<dyn Trait>, Callee::DynSlot) ----

#[test]
fn dyn_owned_user_drop_store_is_admitted_end_to_end() {
    let src = include_str!(
        "../../../tests/language-readiness/dynamic-dispatch/dyn-owned-user-drop-store.zil"
    );
    let lowered = zil_typeck::lower_source("dyn-owned-user-drop-store.zil", src)
        .expect("dyn-owned-user-drop-store lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

// ---- P3 concurrency & stackless async protocols ----------------------------

#[test]
fn stackless_async_go_select_and_blocking_admitted_end_to_end() {
    let src = r#"
fn worker(x: i32) -> i32 {
    yield_now();
    return x + 1;
}
fn main() -> i32 {
    let a = go worker(10);
    let b = go worker(20);
    let first = select {
        v = a.wait() => v,
        v = b.wait() => v,
    };
    let sync_v = blocking(() => first + 1);
    return sync_v;
}
"#;
    let lowered =
        zil_typeck::lower_source("stackless_async_ok.zil", src).expect("stackless async lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn threading_mutex_worker_helpers_is_admitted_end_to_end() {
    let src = include_str!("../../../tests/fixtures/threading/mutex-worker-helpers.zil");
    let lowered = zil_typeck::lower_source("mutex-worker-helpers.zil", src)
        .expect("mutex-worker-helpers lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn stackless_async_sync_block_and_not_send_blocking_are_rejected() {
    let sync_bad = r#"
fn main() -> i32 {
    sync { yield_now() }
    return 0;
}
"#;
    let lowered = zil_typeck::lower_source("sync_bad.zil", sync_bad).expect("lowers");
    assert_ne!(
        format!("{:?}", verdict(lowered.module)),
        "Accepted",
        "yield_now inside sync block must be rejected"
    );

    let not_send_bad = r#"
struct Local { v: i32, }
impl !Send for Local {}
fn f(x: Local) -> i32 { return x.v; }
fn main() -> i32 {
    let lo = Local { v: 1 };
    return blocking(() => f(lo));
}
"#;
    let lowered2 = zil_typeck::lower_source("not_send_bad.zil", not_send_bad).expect("lowers");
    assert_ne!(
        format!("{:?}", verdict(lowered2.module)),
        "Accepted",
        "!Send value passed across blocking() must be rejected"
    );
}

// ---- P4: region contracts and recursive SCCs ------------------------------

#[test]
fn region_contract_returning_wrong_region_is_rejected() {
    let src = r#"
fn bad<@a, @b>(x: i32^a, _y: i32^b) -> i32^b {
    return x.*^;
}
fn main() -> i32 {
    let a: i32 = 1;
    let b: i32 = 2;
    return bad(a^, b^).*;
}
"#;
    let lowered = zil_typeck::lower_source("region_bad.zil", src).expect("lowers");
    let v = format!("{:?}", verdict(lowered.module));
    assert!(
        v.contains("RegionEscape"),
        "expected RegionEscape violation, got {v}"
    );
}

#[test]
fn region_contract_call_site_propagates_input_regions_and_rejects_mismatch() {
    let src = r#"
fn choose<@a>(cond: bool, x: i32^a, y: i32^a) -> i32^a {
    if cond {
        return x.*^;
    }
    return y.*^;
}
fn bad<@a, @b>(cond: bool, x: i32^a, y: i32^b) -> i32^a {
    return choose(cond, x, y);
}
fn main() -> i32 {
    let a: i32 = 1;
    let b: i32 = 2;
    return bad(true, a^, b^).*;
}
"#;
    let lowered = zil_typeck::lower_source("region_choose_bad.zil", src).expect("lowers");
    let v = format!("{:?}", verdict(lowered.module));
    assert!(
        v.contains("RegionEscape"),
        "expected RegionEscape violation, got {v}"
    );
}

#[test]
fn region_contract_returning_matching_region_is_accepted() {
    let src = r#"
fn good<@a, @b>(x: i32^a, _y: i32^b) -> i32^a {
    return x.*^;
}
fn main() -> i32 {
    let a: i32 = 42;
    let b: i32 = 7;
    return good(a^, b^).*;
}
"#;
    let lowered = zil_typeck::lower_source("region_good.zil", src).expect("lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn region_contract_recursive_scc_matching_region_is_accepted() {
    let src = r#"
fn rec<@a, @b>(n: i32, x: i32^a, y: i32^b) -> i32^a {
    if n <= 0 {
        return x.*^;
    }
    return rec(n - 1, x, y);
}
fn main() -> i32 {
    let a: i32 = 9;
    let b: i32 = 3;
    return rec(2, a^, b^).*;
}
"#;
    let lowered = zil_typeck::lower_source("region_rec_good.zil", src).expect("lowers");
    assert_eq!(format!("{:?}", verdict(lowered.module)), "Accepted");
}

#[test]
fn region_contract_recursive_scc_wrong_region_is_rejected() {
    let src = r#"
fn rec_bad<@a, @b>(n: i32, x: i32^a, y: i32^b) -> i32^a {
    if n <= 0 {
        return y.*^;
    }
    return rec_bad(n - 1, x, y);
}
fn main() -> i32 {
    let a: i32 = 9;
    let b: i32 = 3;
    return rec_bad(2, a^, b^).*;
}
"#;
    let lowered = zil_typeck::lower_source("region_rec_bad.zil", src).expect("lowers");
    let v = format!("{:?}", verdict(lowered.module));
    assert!(
        v.contains("RegionEscape"),
        "expected RegionEscape violation, got {v}"
    );
}
