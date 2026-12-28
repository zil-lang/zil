//! Comprehensive regression suite for compiler diagnostic accuracy, expectation
//! provenance, cross-file related locations, aggregation, and structured details.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use zil_base::{Diagnostic, DiagnosticOrigin, DiagnosticRole, ResultCategory};
use zil_driver::{CompileOptions, compile_path, compile_source};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct TempProject {
    dir: PathBuf,
}

impl TempProject {
    fn new(tag: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zil-diag-accuracy-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write source");
        path
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn check_single(src: &str) -> zil_driver::CompileReport {
    let unit =
        zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "test.zil", src);
    compile_source(&unit, &CompileOptions::default())
}

fn find_diag<'a>(diags: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    diags
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected diagnostic `{code}`, got: {diags:#?}"))
}

// =========================================================================
// 1. Cross-file function argument mismatch (NEVER blame caller return type)
// =========================================================================

#[test]
fn cross_file_call_arg_mismatch_points_to_callee_param_not_caller_return() {
    let proj = TempProject::new("cross-file-arg");
    let lib_src = "pub fn accept(target: i32) -> i32 { return target; }\n";
    let main_src = "\
import helper;
fn main() -> i32 {
    let flag = true;
    return helper.accept(flag);
}
";
    let lib_path = proj.write("helper.zil", lib_src);
    let main_path = proj.write("main.zil", main_src);

    let report = compile_path(&main_path, &CompileOptions::default());
    assert_eq!(report.status, ResultCategory::SafeReject);
    let d = find_diag(&report.diagnostics, "E-TYPE-MISMATCH");

    let details = d.details.as_deref().expect("structured details");
    assert_eq!(details.expected_type.as_deref(), Some("i32"));
    assert_eq!(details.found_type.as_deref(), Some("bool"));
    assert_eq!(details.parameter_index, Some(0));
    assert_eq!(details.parameter_name.as_deref(), Some("target"));
    assert_eq!(details.constraint_source.as_deref(), Some("call_argument"));
    assert_eq!(details.origin, Some(DiagnosticOrigin::RootCause));

    // Related location MUST point to `target: i32` inside `helper.zil`, NOT `fn main() -> i32`!
    let expected_rel = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::Expected)
        .expect("expected related location");
    let rel_span = expected_rel.span.expect("related span");
    let rel_file = report
        .source_files
        .get(&rel_span.file)
        .expect("related file recorded");
    assert!(
        rel_file.ends_with("helper.zil"),
        "expected related location in helper.zil (lib={lib_path:?}), got {rel_file:?}"
    );
    let snippet = &lib_src[rel_span.start..rel_span.end];
    assert!(
        snippet.contains("target"),
        "expected related span to cover callee param `target`, got `{snippet}`"
    );
    assert!(
        !expected_rel.message.contains("return type"),
        "must not falsely blame caller return type: {}",
        expected_rel.message
    );
    assert!(
        !d.related
            .iter()
            .any(|r| r.message.contains("because of return type")),
        "must never attach spurious caller return type relation: {:?}",
        d.related
    );
}

// =========================================================================
// 2. Borrow expectation: `fn read(x: i32^)` vs assignment through borrow
// =========================================================================

#[test]
fn call_arg_missing_shared_borrow_suggests_caret_not_deref_assign() {
    let src = "\
fn read(x: i32^) -> i32 {
    return x.*;
}
fn main() -> i32 {
    let v: i32 = 42;
    return read(v);
}
";
    let report = check_single(src);
    assert_eq!(report.status, ResultCategory::SafeReject);
    let d = find_diag(&report.diagnostics, "E-TYPE-MISMATCH");

    let details = d.details.as_deref().expect("structured details");
    assert_eq!(details.reason.as_deref(), Some("missing_shared_borrow"));
    assert_eq!(details.expected_type.as_deref(), Some("i32^"));
    assert_eq!(details.found_type.as_deref(), Some("i32"));
    assert_eq!(details.parameter_index, Some(0));
    assert_eq!(details.parameter_name.as_deref(), Some("x"));

    // Must suggest `v^` and NEVER suggest `p.* = value`!
    let all_notes = d.notes.join("\n");
    assert!(
        all_notes.contains("v^"),
        "expected note suggesting `v^`, got: {all_notes}"
    );
    assert!(
        !all_notes.contains(".*") && !all_notes.contains("left-hand side"),
        "must never emit bogus assign-through-borrow hint on call arg: {all_notes}"
    );
    let sug = details
        .suggestions
        .iter()
        .find(|s| s.id == "insert-shared-borrow")
        .expect("insert-shared-borrow suggestion");
    assert_eq!(sug.edits.len(), 1);
    assert_eq!(sug.edits[0].replacement, "^");
}

#[test]
fn assign_through_borrow_and_exclusive_borrow_cases_are_accurate() {
    // True assignment through borrow -> SHOULD suggest `.*` on LHS.
    let assign_src = "\
fn set_val(p: i32~) -> () {
    p = 7;
}
fn main() -> i32 { return 0; }
";
    let report = check_single(assign_src);
    let d = find_diag(&report.diagnostics, "E-TYPE-MISMATCH");
    let details = d.details.as_deref().expect("details");
    assert_eq!(details.reason.as_deref(), Some("assign_through_borrow"));
    assert_eq!(details.constraint_source.as_deref(), Some("assign_target"));
    assert!(
        d.notes.iter().any(|n| n.contains(".*")),
        "true assign through borrow should suggest `.*`: {:?}",
        d.notes
    );

    // Passing immutable `let v` where `i32~` is expected -> warn about `var`, do NOT emit broken `v~` edit.
    let immut_mut_borrow = "\
fn bump(x: i32~) -> () { x.* = 1; }
fn main() -> i32 {
    let v: i32 = 1;
    bump(v);
    return 0;
}
";
    let report2 = check_single(immut_mut_borrow);
    let d2 = find_diag(&report2.diagnostics, "E-TYPE-MISMATCH");
    let det2 = d2.details.as_deref().expect("details");
    assert_eq!(det2.reason.as_deref(), Some("missing_mut_borrow"));
    assert!(
        d2.notes.iter().any(|n| n.contains("var")),
        "immutable local passed to `~` should note `var`: {:?}",
        d2.notes
    );
    assert!(
        det2.suggestions.is_empty(),
        "must not attach an invalid `v~` edit for immutable local `let v`"
    );

    // Passing `i32^` where `i32` is expected -> suggest `.*`.
    let deref_src = "\
fn take(x: i32) -> i32 { return x; }
fn main() -> i32 {
    let v: i32 = 5;
    let p: i32^ = v^;
    return take(p);
}
";
    let report3 = check_single(deref_src);
    let d3 = find_diag(&report3.diagnostics, "E-TYPE-MISMATCH");
    let det3 = d3.details.as_deref().expect("details");
    assert_eq!(det3.reason.as_deref(), Some("missing_deref"));
    assert!(det3.suggestions.iter().any(|s| s.id == "insert-deref"));
}

// =========================================================================
// 3. Local variable type annotation mismatch (NEVER blame fn return type)
// =========================================================================

#[test]
fn local_annotation_mismatch_points_to_annotation_not_fn_return() {
    let src = "\
fn main() -> i32 {
    let count: i32 = true;
    return 0;
}
";
    let report = check_single(src);
    assert_eq!(report.status, ResultCategory::SafeReject);
    let d = find_diag(&report.diagnostics, "E-TYPE-MISMATCH");
    let details = d.details.as_deref().expect("details");
    assert_eq!(
        details.constraint_source.as_deref(),
        Some("local_annotation")
    );
    let rel = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::Expected)
        .expect("expected related span");
    let sp = rel.span.expect("span");
    let line_of_let = src.find("let count:").unwrap();
    assert!(
        sp.start > line_of_let,
        "related span must point to local `: i32` annotation, not fn return type"
    );
    assert!(
        rel.message.contains("type annotation"),
        "unexpected relation message: {}",
        rel.message
    );
    assert!(
        !d.related.iter().any(|r| r.message.contains("return type")),
        "must not blame enclosing fn return type"
    );
}

// =========================================================================
// 4. Enum / Bool / Option / ErrorUnion non-exhaustive match lists missing arms
// =========================================================================

#[test]
fn nonexhaustive_match_lists_all_missing_enum_variants_and_relates_decl() {
    let src = "\
enum Color {
    Red,
    Green,
    Blue,
}
fn code(c: Color) -> i32 {
    return c match {
        Color.Red => 1,
    };
}
fn main() -> i32 { return code(Color.Red); }
";
    let report = check_single(src);
    assert_eq!(report.status, ResultCategory::SafeReject);
    let d = find_diag(&report.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let details = d.details.as_deref().expect("details");
    assert_eq!(details.reason.as_deref(), Some("missing_match_arms"));
    assert_eq!(
        details.missing_items,
        vec!["Color.Green".to_string(), "Color.Blue".to_string()]
    );
    assert!(
        d.message.contains("Color.Green") && d.message.contains("Color.Blue"),
        "message must list both missing variants: {}",
        d.message
    );
    assert!(
        d.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere),
        "must relate enum declaration: {:?}",
        d.related
    );

    // Adjacent counterexample: bool missing `false`
    let bool_src = "\
fn f(b: bool) -> i32 {
    return b match {
        true => 1,
    };
}
fn main() -> i32 { return f(true); }
";
    let r_bool = check_single(bool_src);
    let d_bool = find_diag(&r_bool.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    assert_eq!(
        d_bool.details.as_deref().unwrap().missing_items,
        vec!["false".to_string()]
    );

    // Adjacent counterexample: Option missing `None`
    let opt_src = "\
fn f(o: Option<i32>) -> i32 {
    return o match {
        Some(v) => v,
    };
}
fn main() -> i32 { return f(Some(1)); }
";
    let r_opt = check_single(opt_src);
    let d_opt = find_diag(&r_opt.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    assert_eq!(
        d_opt.details.as_deref().unwrap().missing_items,
        vec!["None".to_string()]
    );
}

// =========================================================================
// 5. Struct literal & pattern missing multiple fields merged into ONE diagnostic
// =========================================================================

#[test]
fn struct_missing_multiple_fields_merges_into_single_diagnostic() {
    let src = "\
struct Point {
    x: i32,
    y: i32,
    z: i32,
}
fn main() -> i32 {
    let p = Point { x: 1 };
    return p.x;
}
";
    let report = check_single(src);
    assert_eq!(report.status, ResultCategory::SafeReject);
    let missing_diags: Vec<&Diagnostic> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-RECORD-MISSING-FIELD")
        .collect();
    assert_eq!(
        missing_diags.len(),
        1,
        "missing fields `y` and `z` must be merged into ONE diagnostic, got: {missing_diags:#?}"
    );
    let d = missing_diags[0];
    let details = d.details.as_deref().expect("details");
    assert_eq!(details.reason.as_deref(), Some("missing_struct_fields"));
    assert_eq!(
        details.missing_items,
        vec!["y".to_string(), "z".to_string()]
    );
    assert!(d.message.contains("`y`") && d.message.contains("`z`"));
    assert!(
        d.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere)
    );

    // Struct duplicate field relates first occurrence; unknown field offers typo hint.
    let dup_unk_src = "\
struct Pair {
    alpha: i32,
    beta: i32,
}
fn main() -> i32 {
    let p = Pair { alpha: 1, alpha: 2, betaa: 3 };
    return p.alpha;
}
";
    let r2 = check_single(dup_unk_src);
    let d_dup = find_diag(&r2.diagnostics, "E-RECORD-DUPLICATE-FIELD");
    assert!(
        d_dup
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere),
        "duplicate field should point to first occurrence"
    );
    let d_unk = find_diag(&r2.diagnostics, "E-RECORD-UNKNOWN-FIELD");
    assert!(
        d_unk.notes.iter().any(|n| n.contains("beta")),
        "unknown field typo should suggest `beta`: {:?}",
        d_unk.notes
    );

    // Struct field type mismatch relates field declaration.
    let field_ty_src = "\
struct Config {
    retries: i32,
}
fn main() -> i32 {
    let c = Config { retries: false };
    return c.retries;
}
";
    let r3 = check_single(field_ty_src);
    let d_ft = find_diag(&r3.diagnostics, "E-TYPE-MISMATCH");
    let det_ft = d_ft.details.as_deref().expect("details");
    assert_eq!(det_ft.constraint_source.as_deref(), Some("struct_field"));
    assert_eq!(det_ft.parameter_name.as_deref(), Some("retries"));
    assert!(
        d_ft.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Expected)
    );
}

// =========================================================================
// 6. Cross-module private function & item visibility (`E-VISIBILITY` + DefinedHere)
// =========================================================================

#[test]
fn cross_module_private_function_reports_visibility_and_definition_span() {
    let proj = TempProject::new("private-fn");
    let other_src = "\
fn secret() -> i32 { return 7; }
struct Hidden { pub v: i32 }
pub fn public_ok() -> i32 { return secret(); }
";
    let main_src = "\
import other;
fn main() -> i32 {
    return other.secret();
}
";
    proj.write("other.zil", other_src);
    let main_path = proj.write("main.zil", main_src);

    let report = compile_path(&main_path, &CompileOptions::default());
    assert_eq!(report.status, ResultCategory::SafeReject);
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.code == "E-NAME-UNRESOLVED"),
        "private function must NOT be misreported as unknown function: {:#?}",
        report.diagnostics
    );
    let d = find_diag(&report.diagnostics, "E-VISIBILITY");
    let details = d.details.as_deref().expect("details");
    assert_eq!(details.reason.as_deref(), Some("private_item"));
    let def_rel = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::DefinedHere)
        .expect("DefinedHere relation pointing to other.zil");
    let sp = def_rel.span.expect("span");
    let rel_file = report.source_files.get(&sp.file).expect("file");
    assert!(rel_file.ends_with("other.zil"), "got {rel_file}");
    assert!(other_src[sp.start..sp.end].contains("secret"));

    // Adjacent counterexample: truly non-existent function still reports E-NAME-UNRESOLVED.
    let missing_main = "\
import other;
fn main() -> i32 {
    return other.does_not_exist();
}
";
    let missing_path = proj.write("main_missing.zil", missing_main);
    let r_miss = compile_path(&missing_path, &CompileOptions::default());
    assert!(
        r_miss
            .diagnostics
            .iter()
            .any(|d| d.code == "E-NAME-UNRESOLVED")
    );
}

// =========================================================================
// 7. Option<T> and T!E context-aware unwrap / propagation diagnostics
// =========================================================================

#[test]
fn option_and_error_union_mismatches_give_context_appropriate_guidance() {
    // Option<i32> misused as i32 in non-Option fn -> suggest `??`/`match`, NOT `!`.
    let opt_non_opt = "\
fn maybe() -> Option<i32> { return Some(5); }
fn main() -> i32 {
    let x: i32 = maybe();
    return x;
}
";
    let r1 = check_single(opt_non_opt);
    let d1 = find_diag(&r1.diagnostics, "E-TYPE-MISMATCH");
    let det1 = d1.details.as_deref().expect("details");
    assert_eq!(det1.reason.as_deref(), Some("option_not_unwrapped"));
    let notes1 = d1.notes.join("\n");
    assert!(
        notes1.contains("??") && notes1.contains("match"),
        "{notes1}"
    );
    assert!(
        !det1.suggestions.iter().any(|s| s.id == "propagate-option"),
        "must not suggest `!` in a non-Option function"
    );

    // Option<i32> misused as i32 inside `-> Option<i32>` -> MAY suggest `!`.
    let opt_in_opt = "\
fn maybe() -> Option<i32> { return Some(5); }
fn caller() -> Option<i32> {
    let x: i32 = maybe();
    return Some(x);
}
fn main() -> i32 { return 0; }
";
    let r2 = check_single(opt_in_opt);
    let d2 = find_diag(&r2.diagnostics, "E-TYPE-MISMATCH");
    let det2 = d2.details.as_deref().expect("details");
    assert_eq!(det2.reason.as_deref(), Some("option_not_unwrapped"));
    assert!(det2.suggestions.iter().any(|s| s.id == "propagate-option"));

    // T!E misused as T inside compatible `-> i32 ! Err` vs incompatible `-> i32`.
    let err_compat = "\
enum Fail { Bad }
fn work() -> i32 ! Fail { return 1; }
fn run_compat() -> i32 ! Fail {
    let v: i32 = work();
    return v;
}
fn run_plain() -> i32 {
    let v: i32 = work();
    return v;
}
fn main() -> i32 { return 0; }
";
    let r3 = check_single(err_compat);
    let mismatches: Vec<&Diagnostic> = r3
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-TYPE-MISMATCH")
        .collect();
    assert_eq!(mismatches.len(), 2, "got: {mismatches:#?}");
    assert!(
        mismatches[0]
            .details
            .as_deref()
            .unwrap()
            .suggestions
            .iter()
            .any(|s| s.id == "propagate-error-union")
    );
    assert!(
        !mismatches[1]
            .details
            .as_deref()
            .unwrap()
            .suggestions
            .iter()
            .any(|s| s.id == "propagate-error-union")
    );
}

// =========================================================================
// 8. Safety diagnostics (borrow, move, domain, trust) & remaining families
// =========================================================================

#[test]
fn borrow_conflict_move_domain_and_trust_preserve_relations_and_details() {
    // Borrow conflict
    let borrow_src = "\
fn main() -> i32 {
    var x: i32 = 1;
    let r = x^;
    x = 2;
    return r.*;
}
";
    let rb = check_single(borrow_src);
    assert_eq!(rb.status, ResultCategory::SafeReject);
    let db = find_diag(&rb.diagnostics, "E-SAFETY-SOLVE");
    let det_b = db.details.as_deref().expect("safety details");
    assert_eq!(det_b.rule.as_deref(), Some("borrow-conflict"));
    assert_eq!(det_b.origin, Some(DiagnosticOrigin::RootCause));
    assert!(
        db.related
            .iter()
            .any(|r| r.role == DiagnosticRole::BorrowCreated)
    );
    assert!(
        db.related
            .iter()
            .any(|r| r.role == DiagnosticRole::LaterUse)
    );

    // Domain access contract violation
    let domain_src = "\
struct Cell { pub v: i32 }
fn mutate_disallowed<@D>(c: Cell@D) -> i32 with @D^ {
    c.*.v = 9;
    return 0;
}
fn main() -> i32 { return 0; }
";
    let rd = check_single(domain_src);
    assert_eq!(rd.status, ResultCategory::SafeReject);
    let dd = find_diag(&rd.diagnostics, "E-SAFETY-SOLVE");
    assert_eq!(
        dd.details.as_deref().and_then(|x| x.rule.as_deref()),
        Some("domain-contract")
    );
    assert!(
        dd.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Contract)
    );

    // Trust boundary
    let trust_src = "\
fn danger() -> i32 with trust { return 1; }
fn main() -> i32 { return danger(); }
";
    let rt = check_single(trust_src);
    assert_eq!(rt.status, ResultCategory::SafeReject);
    let dt = find_diag(&rt.diagnostics, "E-UNSAFE-REQUIRED");
    assert!(
        dt.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Contract)
    );
}

#[test]
fn if_else_match_arm_trait_impl_and_arity_avoid_duplicates_and_preserve_origins() {
    // if/else mismatch produces a SINGLE diagnostic (no duplicate join error)
    let if_src = "\
fn choose(b: bool) -> i32 {
    let x = if b { 1 } else { false };
    return 0;
}
fn main() -> i32 { return choose(true); }
";
    let r_if = check_single(if_src);
    let if_mismatches: Vec<&Diagnostic> = r_if
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-TYPE-MISMATCH")
        .collect();
    assert_eq!(
        if_mismatches.len(),
        1,
        "if/else branch mismatch should not emit duplicate diagnostics: {if_mismatches:#?}"
    );
    assert_eq!(
        if_mismatches[0]
            .details
            .as_deref()
            .and_then(|d| d.constraint_source.as_deref()),
        Some("if_branch")
    );

    // Trait impl missing 2 required methods merges into ONE diagnostic with missing_items + DefinedHere + RequiredBy
    let trait_src = "\
trait Codec {
    fn encode(self^) -> i32;
    fn decode(self^) -> i32;
}
struct Packet { v: i32 }
impl Codec for Packet {}
fn main() -> i32 { return 0; }
";
    let r_tr = check_single(trait_src);
    let tr_diags: Vec<&Diagnostic> = r_tr
        .diagnostics
        .iter()
        .filter(|d| {
            d.details.as_deref().and_then(|x| x.reason.as_deref()) == Some("missing_trait_methods")
        })
        .collect();
    assert_eq!(tr_diags.len(), 1, "got: {:#?}", r_tr.diagnostics);
    assert_eq!(
        tr_diags[0].details.as_deref().unwrap().missing_items,
        vec!["encode".to_string(), "decode".to_string()]
    );
    assert!(
        tr_diags[0]
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere)
    );
    assert_eq!(
        tr_diags[0]
            .related
            .iter()
            .filter(|r| r.role == DiagnosticRole::RequiredBy)
            .count(),
        2
    );

    // Call arity relates callee declaration
    let arity_src = "\
fn add(a: i32, b: i32) -> i32 { return a + b; }
fn main() -> i32 { return add(1); }
";
    let r_ar = check_single(arity_src);
    let d_ar = find_diag(&r_ar.diagnostics, "E-CALL-ARITY");
    assert!(
        d_ar.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere)
    );

    // Valid program: zero diagnostics, zero prover calls, single Verify
    let ok_src = "fn main() -> i32 { return 42; }\n";
    let r_ok = check_single(ok_src);
    assert_eq!(r_ok.status, ResultCategory::Success);
    assert!(r_ok.diagnostics.is_empty());
    assert_eq!(r_ok.prover_calls, 0);
    assert_eq!(r_ok.external_solver_invocations, 0);
    assert_eq!(r_ok.verification_runs, 1);
}

#[test]
fn remaining_families_syntax_match_arm_pattern_generics_numeric_and_visibility() {
    // Syntax family: missing semicolon
    let syn_src = "fn main() -> i32 { let x = 1 return x; }\n";
    let r_syn = check_single(syn_src);
    assert_eq!(r_syn.status, ResultCategory::SafeReject);
    assert!(
        r_syn
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with("E-PARSE-"))
    );

    // Match arm mismatch produces ONE diagnostic pointing to first arm (no duplicate)
    let match_arm_src = "\
enum Mode { A, B }
fn eval(m: Mode) -> i32 {
    let v = m match {
        Mode.A => 1,
        Mode.B => false,
    };
    return 0;
}
fn main() -> i32 { return eval(Mode.A); }
";
    let r_ma = check_single(match_arm_src);
    let ma_mismatches: Vec<&Diagnostic> = r_ma
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-TYPE-MISMATCH")
        .collect();
    assert_eq!(
        ma_mismatches.len(),
        1,
        "match arm mismatch should not duplicate: {ma_mismatches:#?}"
    );
    assert_eq!(
        ma_mismatches[0]
            .details
            .as_deref()
            .and_then(|d| d.constraint_source.as_deref()),
        Some("match_arm")
    );

    // Struct pattern missing 2 fields merges into ONE diagnostic
    let pat_src = "\
struct Box3 { a: i32, b: i32, c: i32 }
fn read_a(v: Box3) -> i32 {
    let Box3 { a } = v;
    return a;
}
fn main() -> i32 { return 0; }
";
    let r_pat = check_single(pat_src);
    let pat_diags: Vec<&Diagnostic> = r_pat
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-RECORD-MISSING-FIELD")
        .collect();
    assert_eq!(pat_diags.len(), 1, "got: {pat_diags:#?}");
    assert_eq!(
        pat_diags[0].details.as_deref().unwrap().missing_items,
        vec!["b".to_string(), "c".to_string()]
    );

    // Numeric conversion mismatch carries `numeric_conversion` reason + explicit cast note
    let num_src = "\
fn main() -> i32 {
    let big: i64 = 10;
    let small: i32 = big;
    return small;
}
";
    let r_num = check_single(num_src);
    let d_num = find_diag(&r_num.diagnostics, "E-TYPE-MISMATCH");
    assert_eq!(
        d_num.details.as_deref().and_then(|x| x.reason.as_deref()),
        Some("numeric_conversion")
    );
    assert!(d_num.notes.iter().any(|n| n.contains("i32(")));

    // Cross-module private struct type, private field, and private trait
    let proj = TempProject::new("private-items-all");
    let lib_src = "\
struct SecretStruct { pub x: i32 }
pub struct PublicBox { hidden: i32, pub open: i32 }
trait SecretTrait { fn ping(self^) -> i32; }
";
    proj.write("secret_mod.zil", lib_src);

    let use_struct = "\
import secret_mod;
fn main() -> i32 {
    let s = secret_mod.SecretStruct { x: 1 };
    return s.x;
}
";
    let r_ps = compile_path(
        &proj.write("use_struct.zil", use_struct),
        &CompileOptions::default(),
    );
    let d_ps = find_diag(&r_ps.diagnostics, "E-VISIBILITY");
    assert!(
        d_ps.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere)
    );

    let use_trait = "\
import secret_mod;
struct Local { v: i32 }
impl secret_mod.SecretTrait for Local { fn ping(self^) -> i32 { return 0; } }
fn main() -> i32 { return 0; }
";
    let r_pt = compile_path(
        &proj.write("use_trait.zil", use_trait),
        &CompileOptions::default(),
    );
    let d_pt = find_diag(&r_pt.diagnostics, "E-VISIBILITY");
    assert!(
        d_pt.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere)
    );

    // Name resolution typo suggestion
    let typo_src = "\
fn main() -> i32 {
    let counter: i32 = 1;
    return countre;
}
";
    let r_typo = check_single(typo_src);
    let d_typo = find_diag(&r_typo.diagnostics, "E-NAME-UNRESOLVED");
    assert!(
        d_typo.notes.iter().any(|n| n.contains("counter")),
        "expected did-you-mean `counter`, got: {:?}",
        d_typo.notes
    );
}
