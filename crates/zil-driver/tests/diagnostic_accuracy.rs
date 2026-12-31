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

// =========================================================================
// 9. Match exhaustiveness: cross-module qualification, nested payloads, guards
// =========================================================================

#[test]
fn cross_module_enum_match_qualifies_missing_variants_with_import_or_alias() {
    let proj = TempProject::new("cross-mod-match");
    let model_src = "\
pub enum Color {
    Red,
    Green,
    Blue,
}
";
    proj.write("model.zil", model_src);

    // Direct import: `import model;` -> `model.Color.Green`, `model.Color.Blue`
    let main_direct = "\
import model;
fn f(c: model.Color) -> i32 {
    return c match {
        model.Color.Red => 1,
    };
}
fn main() -> i32 { return f(model.Color.Red); }
";
    let r_direct = compile_path(
        &proj.write("main_direct.zil", main_direct),
        &CompileOptions::default(),
    );
    assert_eq!(r_direct.status, ResultCategory::SafeReject);
    let d_direct = find_diag(&r_direct.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det_direct = d_direct.details.as_deref().expect("details");
    assert_eq!(
        det_direct.missing_items,
        vec![
            "model.Color.Green".to_string(),
            "model.Color.Blue".to_string(),
        ],
        "cross-module enum missing_items must include `model.` qualifier: {:?}",
        det_direct.missing_items
    );

    // Aliased import: `import model as m;` -> `m.Color.Green`, `m.Color.Blue`
    let main_alias = "\
import model as m;
fn f(c: m.Color) -> i32 {
    return c match {
        m.Color.Red => 1,
    };
}
fn main() -> i32 { return f(m.Color.Red); }
";
    let r_alias = compile_path(
        &proj.write("main_alias.zil", main_alias),
        &CompileOptions::default(),
    );
    assert_eq!(r_alias.status, ResultCategory::SafeReject);
    let d_alias = find_diag(&r_alias.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det_alias = d_alias.details.as_deref().expect("details");
    assert_eq!(
        det_alias.missing_items,
        vec!["m.Color.Green".to_string(), "m.Color.Blue".to_string()],
        "aliased cross-module enum missing_items must use import alias `m.`: {:?}",
        det_alias.missing_items
    );
}

#[test]
fn nested_bool_payload_enum_match_reports_exact_witnesses_without_false_missing() {
    // Boss counterexample 1: Blue(true) + Blue(false) completely cover Blue(bool).
    // Only E.Red and E.Green are missing — MUST NOT report E.Blue(_)!
    let src_full_blue = "\
enum E {
    Red,
    Blue(bool),
    Green,
}
fn f(e: E) -> i32 {
    return e match {
        E.Blue(true) => 1,
        E.Blue(false) => 2,
    };
}
fn main() -> i32 { return f(E.Red); }
";
    let r1 = check_single(src_full_blue);
    assert_eq!(r1.status, ResultCategory::SafeReject);
    let d1 = find_diag(&r1.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det1 = d1.details.as_deref().expect("details");
    assert_eq!(
        det1.missing_items,
        vec!["E.Red".to_string(), "E.Green".to_string()],
        "Blue(true) + Blue(false) fully cover Blue(bool); must not report E.Blue(_): {:?}",
        det1.missing_items
    );

    // Partial nested payload: Red, Green, Blue(true) covered -> missing ONLY E.Blue(false) (NOT E.Blue(_)).
    let src_partial_blue = "\
enum E {
    Red,
    Blue(bool),
    Green,
}
fn f(e: E) -> i32 {
    return e match {
        E.Red => 0,
        E.Blue(true) => 1,
        E.Green => 2,
    };
}
fn main() -> i32 { return f(E.Red); }
";
    let r2 = check_single(src_partial_blue);
    assert_eq!(r2.status, ResultCategory::SafeReject);
    let d2 = find_diag(&r2.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det2 = d2.details.as_deref().expect("details");
    assert_eq!(
        det2.missing_items,
        vec!["E.Blue(false)".to_string()],
        "partial nested bool payload must report concrete witness `E.Blue(false)`: {:?}",
        det2.missing_items
    );
}

#[test]
fn guarded_match_arm_does_not_count_as_covering_variant() {
    let src = "\
enum Color {
    Red,
    Green,
    Blue,
}
fn f(c: Color, flag: bool) -> i32 {
    return c match {
        Color.Red if flag => 1,
        Color.Green => 2,
        Color.Blue => 3,
    };
}
fn main() -> i32 { return f(Color.Red, true); }
";
    let r = check_single(src);
    assert_eq!(r.status, ResultCategory::SafeReject);
    let d = find_diag(&r.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det = d.details.as_deref().expect("details");
    assert_eq!(
        det.missing_items,
        vec!["Color.Red".to_string()],
        "guarded arm must never count as covering Color.Red: {:?}",
        det.missing_items
    );
    assert!(
        d.notes.iter().any(|n| n.contains("guard")),
        "guarded non-exhaustive match should mention guards: {:?}",
        d.notes
    );
}

#[test]
fn tuple_and_struct_nested_payload_match_witnesses_are_concrete() {
    // Tuple `(bool, bool)` missing `(true, false)`
    let tuple_src = "\
fn f(p: (bool, bool)) -> i32 {
    return p match {
        (true, true) => 1,
        (false, true) => 2,
        (false, false) => 3,
    };
}
fn main() -> i32 { return f((true, true)); }
";
    let rt = check_single(tuple_src);
    assert_eq!(rt.status, ResultCategory::SafeReject);
    let dt = find_diag(&rt.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det_t = dt.details.as_deref().expect("details");
    assert_eq!(
        det_t.missing_items,
        vec!["(true, false)".to_string()],
        "tuple match should reconstruct exact missing witness `(true, false)`: {:?}",
        det_t.missing_items
    );

    // Struct `Flags { a: bool, b: bool }` missing `Flags { a: true, b: false }`
    let struct_src = "\
struct Flags {
    a: bool,
    b: bool,
}
fn f(fl: Flags) -> i32 {
    return fl match {
        Flags { a: true, b: true } => 1,
        Flags { a: false, b: true } => 2,
        Flags { a: false, b: false } => 3,
    };
}
fn main() -> i32 { return f(Flags { a: true, b: true }); }
";
    let rs = check_single(struct_src);
    assert_eq!(rs.status, ResultCategory::SafeReject);
    let ds = find_diag(&rs.diagnostics, "E-MATCH-NONEXHAUSTIVE");
    let det_s = ds.details.as_deref().expect("details");
    assert_eq!(
        det_s.missing_items,
        vec!["Flags { a: true, b: false }".to_string()],
        "struct match should reconstruct exact missing witness: {:?}",
        det_s.missing_items
    );
}

// =========================================================================
// 10. DiagnosticOrigin::Derived vs DiagnosticOrigin::RootCause provenance
// =========================================================================

#[test]
fn diagnostic_origin_distinguishes_derived_cascades_from_independent_root_causes() {
    // Case A: Poisoned type variable from an earlier unresolved name causes a Derived
    // `E-TYPE-INFERENCE` on member selection.
    let poisoned_var_src = "\
fn pick<T>(a: Option<T>, b: T) -> T {
    return a match {
        Some(v) => v,
        None => b,
    };
}
fn main() -> i32 {
    let x = pick(None, unknown_val);
    return x.field;
}
";
    let r_var = check_single(poisoned_var_src);
    assert_eq!(r_var.status, ResultCategory::SafeReject);
    let d_root = find_diag(&r_var.diagnostics, "E-NAME-UNRESOLVED");
    assert_eq!(
        d_root.details.as_deref().and_then(|d| d.origin),
        Some(DiagnosticOrigin::RootCause)
    );
    let d_inf = find_diag(&r_var.diagnostics, "E-TYPE-INFERENCE");
    let det_inf = d_inf
        .details
        .as_deref()
        .expect("details on E-TYPE-INFERENCE");
    assert_eq!(
        det_inf.origin,
        Some(DiagnosticOrigin::Derived),
        "E-TYPE-INFERENCE caused by error-poisoned type var must be Derived: {d_inf:#?}"
    );
    assert_eq!(
        det_inf.reason.as_deref(),
        Some("type_inference_after_error")
    );
    assert!(
        d_inf
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::Input),
        "derived type-inference diagnostic should relate back to root-cause span: {:?}",
        d_inf.related
    );

    // Case B: Assignment to a failed target expression (`s.missing = 2`) produces a RootCause
    // `E-UNKNOWN-FIELD` and a Derived `E-ASSIGN-TARGET`.
    let assign_err_src = "\
struct Boxed {
    val: i32,
}
fn main() -> i32 {
    var s = Boxed { val: 1 };
    s.missing = 2;
    return s.val;
}
";
    let r_asg = check_single(assign_err_src);
    assert_eq!(r_asg.status, ResultCategory::SafeReject);
    let d_fld = find_diag(&r_asg.diagnostics, "E-UNKNOWN-FIELD");
    assert_eq!(
        d_fld.details.as_deref().and_then(|d| d.origin),
        Some(DiagnosticOrigin::RootCause)
    );
    let d_tgt = find_diag(&r_asg.diagnostics, "E-ASSIGN-TARGET");
    let det_tgt = d_tgt
        .details
        .as_deref()
        .expect("details on E-ASSIGN-TARGET");
    assert_eq!(
        det_tgt.origin,
        Some(DiagnosticOrigin::Derived),
        "E-ASSIGN-TARGET on an error expression must be Derived: {d_tgt:#?}"
    );
    assert_eq!(det_tgt.reason.as_deref(), Some("assign_target_after_error"));

    // Case C: Two independent bugs in the same function MUST both remain RootCause.
    let two_bugs_src = "\
fn main() -> i32 {
    let a: i32 = true;
    let b: bool = 42;
    return a;
}
";
    let r_two = check_single(two_bugs_src);
    let mismatches: Vec<&Diagnostic> = r_two
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-TYPE-MISMATCH")
        .collect();
    assert_eq!(mismatches.len(), 2, "got: {mismatches:#?}");
    for m in mismatches {
        let det = m.details.as_deref().expect("details");
        assert_eq!(
            det.origin,
            Some(DiagnosticOrigin::RootCause),
            "independent errors must remain RootCause: {m:#?}"
        );
        assert!(
            det.reason.is_some(),
            "type mismatch must carry structured reason: {m:#?}"
        );
    }

    // Case D: Direct assignment to a well-typed rvalue (`make() = 2`) MUST be RootCause.
    let rvalue_assign_src = "\
fn make() -> i32 { return 1; }
fn main() -> i32 {
    make() = 2;
    return 0;
}
";
    let r_rv = check_single(rvalue_assign_src);
    let d_rv = find_diag(&r_rv.diagnostics, "E-ASSIGN-TARGET");
    let det_rv = d_rv.details.as_deref().expect("details");
    assert_eq!(det_rv.origin, Some(DiagnosticOrigin::RootCause));
    assert_eq!(det_rv.reason.as_deref(), Some("not_a_place"));
}

// =========================================================================
// 11. Scope/region parameter mismatch diagnostics
// =========================================================================

#[test]
fn region_mismatch_displays_conflicting_scopes_provenance_and_preserves_elision_semantics() {
    // Wildcard return scope `El<@_>` with anonymous parameter scope `u: Ui@` MUST still
    // be rejected with E-TYPE-MISMATCH, rendering `El<@_>` vs `El<@u>` with provenance
    // labels and a confirmed explicit-scope signature suggestion.
    let repro = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid(u: Ui@) -> El<@_> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
    let report = check_single(repro);
    assert_eq!(report.status, ResultCategory::SafeReject);
    let d = find_diag(&report.diagnostics, "E-TYPE-MISMATCH");
    let det = d.details.as_deref().expect("details");
    assert_eq!(det.reason.as_deref(), Some("scope_mismatch"));
    assert_eq!(det.expected_type.as_deref(), Some("El<@_>"));
    assert_eq!(det.found_type.as_deref(), Some("El<@u>"));
    assert!(
        d.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Expected && r.span.is_some()),
        "expected return-type span: {:?}",
        d.related
    );
    assert!(
        d.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Input && r.span.is_some()),
        "expected input parameter span: {:?}",
        d.related
    );
    assert!(
        det.suggestions
            .iter()
            .any(|s| s.message.contains("fn kid<@r>(u: Ui@r) -> El<@r>")),
        "expected confirmed signature suggestion: {:?}",
        det.suggestions
    );

    // The suggested explicit-scope signature must pass full verification.
    let fixed = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid<@r>(u: Ui@r) -> El<@r> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
    let ok = check_single(fixed);
    assert_eq!(
        ok.status,
        ResultCategory::Success,
        "suggested signature must verify cleanly: {:?}",
        ok.diagnostics
    );

    // Distinct named scopes in array elements, call arguments, and if/else unify path.
    let call_and_array = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn take_pair<@r>(a: El<@r>, b: El<@r>) -> i32 { 0 }
fn bad_call<@a, @b>(e1: El<@a>, e2: El<@b>) -> i32 { take_pair(e1, e2) }
fn bad_branch<@a, @b>(cond: bool, e1: El<@a>, e2: El<@b>) -> El<@a> {
    if cond { e1 } else { e2 }
}
fn main() -> i32 { 0 }
";
    let r2 = check_single(call_and_array);
    assert_eq!(r2.status, ResultCategory::SafeReject);
    let mismatches: Vec<&Diagnostic> = r2
        .diagnostics
        .iter()
        .filter(|d| d.code == "E-TYPE-MISMATCH")
        .collect();
    assert!(
        !mismatches.is_empty(),
        "expected E-TYPE-MISMATCH diagnostics"
    );
    for m in mismatches {
        let mdet = m.details.as_deref().expect("details");
        assert_eq!(mdet.reason.as_deref(), Some("scope_mismatch"), "{m:#?}");
        assert_ne!(
            mdet.expected_type, mdet.found_type,
            "must never render identical expected/found types on scope mismatch: {m:#?}"
        );
        assert!(
            m.related
                .iter()
                .any(|r| r.role == DiagnosticRole::DefinedHere && r.span.is_some()),
            "expected scope parameter declaration provenance: {:?}",
            m.related
        );
        assert!(
            mdet.suggestions.is_empty(),
            "named `@a` vs `@b` mismatch must not emit a speculative rewrite: {:?}",
            mdet.suggestions
        );
    }
}
