//! End-to-End Benchmarks & Adversarial Mutation Suite for ZIL V4+ First-Class Formalization.
//!
//! Covers:
//! - B1: First-class `#model`/`#lemma`/`#law`/`Trait` contracts, K1–K8 Proof Kernel & Level-4 Lean Comparator
//! - B2: Native `ArithCert` + dual `Vec.at_mut(i)` / `Vec.at_mut(j)` execution + `Proof<P>` authorization isolation
//! - B3: Real `examples/mainline/zui-vlist/` bug detection (L2) + patched L3 `--strict` (cvc5 + Alethe!) + mutations
//! - B4: Sequential `unsafe` + `#ghost linear` + `Drop`/`close` settlement + FFI `has_nul` preconditions
//! - B6: Bit-for-bit identical LLVM IR and native -O2 object bytes with vs. without formal annotations & `.zilp`

#![allow(clippy::field_reassign_with_default)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use zil_base::ResultCategory;
use zil_driver::{
    CompileOptions, NativeBackend, ObligationStatus, ProveCliOptions, ProveOptions, ProveVerdict,
    SmtSolver, Stage, VerificationLevel, compile_path, prove_path, prove_source,
};
use zil_prove::{
    ComparatorError, DomainReadFootprint, LeanProofReceipt, StateVersionTracker, TrustLedger,
    check_domain_stability, check_k3_strict_positivity, check_spec_fidelity, lower_spec_module,
    run_lean_verifier, verify_lean_receipt,
};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

// ============================================================================
// B1: First-Class Theorems, Trait Laws, K1–K8 Kernel & Hardened Lean 4 Comparator
// ============================================================================

#[test]
fn b1_first_class_theorems_kernel_and_lean_comparator() {
    let lean_dir = unique_temp_dir("zil_b1_lean");

    let src = r#"
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}

#lemma wanted_split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases matches_query(head, q) {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}

pub trait Combiner {
    #model fn view(self^) -> Seq<i64>
    #law assoc(a: Seq<i64>, b: Seq<i64>, c: Seq<i64>): (a ++ b) ++ c == a ++ (b ++ c)
    fn combine(self^, x: i64) -> i64;
}

pub struct Acc {
    pub val: i64;
}

impl Combiner for Acc {
    #model fn view(self^) -> Seq<i64> { [self.val] }
    fn combine(self^, x: i64) -> i64 {
        return self.val +% x
    }
}

pub fn add_nonneg(a: i64, b: i64) -> i64 {
    return a + b
}

#spec add_nonneg {
    requires 0 <= a && a <= 1000 && 0 <= b && b <= 1000
    no_trap
    ensures result == a + b
}

pub fn main() -> i64 {
    let c = Acc { val: 40 }
    return c.combine(2)
}
"#;

    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: Some(lean_dir.clone()),
        ..ProveOptions::default()
    };

    let rep = prove_source("b1_theorems", src, None, &opts);
    let proved = rep
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("proved module: diags={:?}", rep.diagnostics));
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Proved),
        "B1 must prove cleanly under strict cvc5+Alethe; failures={:?}, obligations={:?}",
        proved.trust_ledger.failures,
        proved.trust_ledger.obligations
    );
    assert_eq!(proved.metrics.verifier_adapter_loc, 0);
    assert!(
        proved.trust_ledger.kernel_checked_lemmas.len() >= 2,
        "expected wanted_split + Combiner::assoc kernel-checked: {:?}",
        proved.trust_ledger.kernel_checked_lemmas
    );
    assert!(
        !proved.trust_ledger.smt_checked_proofs.is_empty(),
        "expected cvc5+Alethe proof-checked VCs for add_nonneg"
    );
    assert!(
        !proved.exported_lean.is_empty(),
        "expected exported Lean 4 theorem(s)"
    );

    // Check real `.lean` file written to disk and test ALL 5 hardened Lean Comparator checks!
    let thm = &proved.exported_lean[0];
    assert!(thm.file_path.is_file(), "exported .lean file must exist");
    let lean_text = fs::read_to_string(&thm.file_path).expect("read lean file");
    assert!(lean_text.contains("theorem wanted_split"));

    let honest = LeanProofReceipt {
        theorem_name: thm.name.clone(),
        checked_statement: thm.canonical_statement.clone(),
        checked_defs_fp: thm.transitive_defs_fp.clone(),
        checked_file_sha256: thm.lean_source_sha256.clone(),
        used_axioms: vec!["propext".to_owned(), "Quot.sound".to_owned()],
        exit_code: 0,
        executed_lean_binary: true,
    };
    assert!(verify_lean_receipt(thm, &honest).is_ok());

    // P1 Attack 0a: mismatched theorem name MUST be rejected!
    let mut wrong_name = honest.clone();
    wrong_name.theorem_name = "different_theorem".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &wrong_name),
        Err(ComparatorError::TheoremNameMismatch { .. })
    ));

    // P1 Attack 0b: unexecuted hand-constructed receipt MUST be rejected!
    let mut unexecuted = honest.clone();
    unexecuted.executed_lean_binary = false;
    assert!(matches!(
        verify_lean_receipt(thm, &unexecuted),
        Err(ComparatorError::UnverifiedExecution)
    ));

    // P1 Attacks 1-3: sorryAx, weakened statement, tampered defs FP!
    let mut with_sorry = honest.clone();
    with_sorry.used_axioms.push("sorryAx".to_owned());
    assert!(matches!(
        verify_lean_receipt(thm, &with_sorry),
        Err(ComparatorError::ForbiddenAxiom { .. })
    ));

    let mut weakened = honest.clone();
    weakened.checked_statement = "True".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &weakened),
        Err(ComparatorError::StatementMismatch { .. })
    ));

    let mut bad_fp = honest.clone();
    bad_fp.checked_defs_fp = "0000".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &bad_fp),
        Err(ComparatorError::DefinitionFingerprintMismatch { .. })
    ));

    // P1 Live L4 check: when `lean` binary is absent on PATH, `run_lean_verifier` MUST return
    // `LeanBinaryNotFound` and `--mode lean` MUST return `ProveVerdict::Incomplete` (NEVER faking Proved!).
    if Command::new("lean").arg("--version").output().is_err() {
        assert!(matches!(
            run_lean_verifier(thm),
            Err(ComparatorError::LeanBinaryNotFound { .. })
        ));
        let mut l4_opts = opts.clone();
        l4_opts.prove.level = VerificationLevel::Lean;
        let l4_rep = prove_source("b1_l4_honest", src, None, &l4_opts);
        assert_eq!(
            l4_rep.verdict(),
            Some(ProveVerdict::Incomplete),
            "L4 mode without installed `lean` binary MUST be Incomplete (never fake Proved!)"
        );
        assert!(!l4_rep.is_proved());
    }

    // P1 Attack 4 & 5: tampered disk file & deleted disk file MUST be rejected!
    fs::write(&thm.file_path, "-- tampered\n").expect("tamper lean file");
    assert!(matches!(
        verify_lean_receipt(thm, &honest),
        Err(ComparatorError::ExportedFileTampered { .. })
    ));
    fs::remove_file(&thm.file_path).expect("delete lean file");
    assert!(matches!(
        verify_lean_receipt(thm, &honest),
        Err(ComparatorError::ExportedFileMissing { .. })
    ));

    println!(
        "[B1] PROVED (strict=cvc5+Alethe): kernel_lemmas={}, smt_alethe={}, lean_exported={}, metrics={:?}",
        proved.trust_ledger.kernel_checked_lemmas.len(),
        proved.trust_ledger.smt_checked_proofs.len(),
        proved.exported_lean.len(),
        proved.metrics
    );

    let _ = fs::remove_dir_all(&lean_dir);
}

#[test]
fn b1_adversarial_kernel_k1_to_k8_and_sidecar_rejections() {
    let mut opts = ProveCliOptions::default();
    opts.prove.level = VerificationLevel::Smt;
    opts.prove.solver = SmtSolver::Z3;

    // P0-2 GPT-6 EXACT counterexample: `apply identity(x)` MUST NOT prove `ensures false`!
    let p0_2_false = r#"
#lemma identity(x: i64) {
    ensures x == x
    #proof { refl }
}
#lemma unrelated(x: i64) {
    ensures false
    #proof { apply identity(x) }
}
pub fn main() -> i64 { return 0 }
"#;
    let r = prove_source("p0_2_false", p0_2_false, None, &opts);
    assert!(
        !r.is_proved(),
        "P0-2: apply identity(x) MUST NEVER prove `ensures false`!"
    );

    // P0-2 Multi-ensures: second `ensures false` MUST NOT be dropped!
    let p0_2_multi = r#"
#lemma two_ensures(x: i64) {
    ensures x == x
    ensures false
    #proof { refl }
}
pub fn main() -> i64 { return 0 }
"#;
    assert!(!prove_source("p0_2_multi", p0_2_multi, None, &opts).is_proved());

    // P0-2 `calc` chain with mismatched endpoints MUST be rejected!
    let p0_2_calc = r#"
#lemma bad_calc(x: i64, y: i64) {
    ensures x == y
    #proof { calc { x == x } }
}
pub fn main() -> i64 { return 0 }
"#;
    assert!(!prove_source("p0_2_calc", p0_2_calc, None, &opts).is_proved());

    // K2: Non-terminating self-recursion `impossible() -> Proof<False> { impossible() }` MUST be rejected!
    let k2_loop = r#"
#lemma impossible() -> Proof<False> {
    ensures false
    #proof {
        apply impossible()
    }
}
pub fn main() -> i64 { return 0 }
"#;
    assert!(!prove_source("k2_loop", k2_loop, None, &opts).is_proved());

    // K2: Non-decreasing induction hypothesis `ih(a)` instead of `ih(tail)` MUST be rejected!
    let k2_bad_ih = r#"
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}
#lemma bad_split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: { ih(a) }
        }
    }
}
pub fn main() -> i64 { return 0 }
"#;
    assert!(!prove_source("k2_bad_ih", k2_bad_ih, None, &opts).is_proved());

    // K3, K5, K6, K7 checks
    assert!(check_k3_strict_positivity("Bad", &["(Bad -> Prop)"]).is_err());

    let mut tracker = StateVersionTracker::default();
    let _v0 = tracker.bind_proof("p_sorted", "xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_ok());
    tracker.record_mutation("xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_err());

    let k6_cycle = r#"
#lemma lem_a(x: i64) {
    ensures x == x
    #proof { apply lem_b(x) }
}
#lemma lem_b(x: i64) {
    ensures x == x
    #proof { apply lem_a(x) }
}
pub fn main() -> i64 { return 0 }
"#;
    assert!(!prove_source("k6_cycle", k6_cycle, None, &opts).is_proved());

    let k7_dup = r#"
#ghost linear struct FdPerm {
    fd: i32;
}
pub fn sneaky(x: i64, ghost p: Proof<FdPerm>) -> i64 {
    return x
}
pub fn main() -> i64 { return sneaky(1, ghost 0) }
"#;
    assert!(!prove_source("k7_dup", k7_dup, None, &opts).is_proved());

    // Sidecar orphan rule & `#axiom` prohibition
    let base_src = "pub fn local_fn(x: i64) -> i64 { return x }\npub fn main() -> i64 { return local_fn(1) }\n";
    let orphan_sidecar = "#spec foreign_mod.other_fn { ensures result == 0 }\n";
    assert_ne!(
        prove_source("orphan_test", base_src, Some(orphan_sidecar), &opts).status,
        ResultCategory::Success
    );
    let axiom_sidecar = "#axiom sneaky_ax { ensures false }\n";
    assert_ne!(
        prove_source("axiom_sidecar_test", base_src, Some(axiom_sidecar), &opts).status,
        ResultCategory::Success
    );

    // P0-2 Content-Level SpecIR Fidelity: replacing an `ensures` expression with `false` while
    // keeping declaration & clause counts IDENTICAL MUST be rejected!
    let unit = zil_base::SourceUnit::new(
        zil_base::FileId(0),
        zil_base::ModuleId(0),
        "fid.zil".to_owned(),
        "pub fn f(x: i64) -> i64 { return x }\n#spec f { ensures result == x }\n".to_owned(),
    );
    let parsed = zil_syntax::parse_with_limits(&unit, &zil_base::Limits::default())
        .into_result()
        .expect("parse");
    let mut lowered = lower_spec_module("fid", &parsed, &[]).expect("lower");
    assert!(check_spec_fidelity(&parsed, &[], &lowered).is_ok());
    // Mutate content WITHOUT changing counts!
    lowered.specs[0].clauses[0] =
        zil_syntax::formal::FormalClause::Ensures(zil_syntax::formal::FormalExpr::Bool(false));
    assert!(
        check_spec_fidelity(&parsed, &[], &lowered).is_err(),
        "P0-2: SpecIR content fidelity MUST reject mutated proposition with identical counts!"
    );

    // P0-2 Fail-Closed TrustLedger: Truncated / Unknown / Unsupported / Unproved NEVER clean!
    for bad_status in [
        ObligationStatus::Truncated,
        ObligationStatus::Unknown,
        ObligationStatus::Unsupported,
        ObligationStatus::Unproved,
    ] {
        let mut ledger = TrustLedger::default();
        ledger.record_obligation("test_ob", "test", bad_status, "incomplete", None);
        assert!(ledger.failures.is_empty());
        assert!(
            !ledger.is_clean(),
            "TrustLedger with {bad_status:?} and 0 failures MUST NOT be clean!"
        );
        assert_eq!(
            ledger.verdict(VerificationLevel::Smt, false),
            ProveVerdict::Incomplete
        );
    }

    // P0-3 Semantic Alethe: invalid resolution (`x = 1`, `x >= 0` -> `(cl)`) MUST be rejected!
    let invalid_alethe = r#"
(assume a0 (= x 1))
(assume a1 (>= x 0))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
    assert!(
        zil_prove::alethe::verify_alethe_proof(
            invalid_alethe,
            &["(= x 1)".to_owned(), "(>= x 0)".to_owned()]
        )
        .is_err(),
        "P0-3: invalid Alethe resolution MUST be rejected!"
    );
}

// ============================================================================
// B2: Native ArithCert + Dual Vec.at_mut Swap, Proof<P> Isolation & P0-1 Soundness
// ============================================================================

#[test]
fn b2_native_arith_cert_dual_vec_at_mut_and_proof_isolation() {
    let dir = unique_temp_dir("zil_b2_native");

    // 1. Chained inequalities `0 <= i && i < k && k <= j && j < v.len()` + scaled `2*i - 2*j <= -1`
    //    compiled to REAL native executable via clang and executed!
    let src = r#"
fn swap_chained(v: Vec<i64>~, i: i64, k: i64, j: i64) {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        let tmp = a.*
        a.* = b.*
        b.* = tmp
    }
}

fn swap_scaled(v: Vec<i64>~, i: i64, j: i64) {
    if 0 <= i && 0 <= j && i < v.len() && j < v.len() && 2 * i - 2 * j <= -1 {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        let tmp = a.*
        a.* = b.*
        b.* = tmp
    }
}

pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(10)
    v.push(20)
    v.push(30)
    v.push(40)
    swap_chained(v~, 0, 2, 3)
    swap_scaled(v~, 1, 2)
    if v.at(0).* == 40 && v.at(1).* == 30 && v.at(2).* == 20 && v.at(3).* == 10 {
        return 42
    }
    return 1
}
"#;
    let src_path = dir.join("swap_native.zil");
    let exe_path = dir.join("swap_native_bin");
    fs::write(&src_path, src).expect("write swap_native.zil");

    let mut opts = CompileOptions::default();
    opts.backend = NativeBackend::Clang;
    opts.stop_after = Stage::Build;
    opts.output = Some(exe_path.clone());

    let report = compile_path(&src_path, &opts);
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "B2 native build with ArithCert dual Vec.at_mut must succeed: {:?}",
        report.diagnostics
    );
    let run_status = Command::new(&exe_path)
        .status()
        .expect("execute swap_native_bin");
    assert_eq!(
        run_status.code(),
        Some(42),
        "native swap_chained + swap_scaled binary must return exact swapped exit code 42"
    );

    // 2. Security Boundary Test: `Proof<i != j>` MUST NEVER authorize Layer-1 dual `Vec.at_mut`!
    let bypass_attempt = r#"
fn try_bypass(v: Vec<i64>~, i: i64, j: i64, ghost distinct: Proof<i != j>) {
    let a = v.at_mut(i)
    let b = v.at_mut(j)
    let tmp = a.*
    a.* = b.*
    b.* = tmp
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(1)
    v.push(2)
    try_bypass(v~, 0, 1, ghost 0)
    return 0
}
"#;
    let bypass_path = dir.join("bypass.zil");
    fs::write(&bypass_path, bypass_attempt).expect("write bypass.zil");
    let mut check_opts = CompileOptions::default();
    check_opts.stop_after = Stage::Verify;
    assert_eq!(
        compile_path(&bypass_path, &check_opts).status,
        ResultCategory::SafeReject,
        "Layer 1 MUST reject dual Vec.at_mut when only Layer-2 Proof<i != j> is supplied!"
    );

    // 3. P0-1 GPT-6 Reassignment Soundness Counterexample (`var d = 0; let s = 1; let x = s + d; d = s`):
    //    `d == x == 1` at runtime; Layer 1 MUST reject dual `v.at_mut(d)` / `v.at_mut(x)`!
    let p0_1_repro = r#"
fn alias_reassign(v: Vec<i64>~) {
    var d: i64 = 0
    let s: i64 = 1
    let x: i64 = s + d
    d = s
    let a = v.at_mut(d)
    let b = v.at_mut(x)
    a.* = 10
    b.* = 20
}
pub fn main() -> i64 { return 0 }
"#;
    let p0_1_path = dir.join("p0_1_repro.zil");
    fs::write(&p0_1_path, p0_1_repro).expect("write p0_1_repro.zil");
    assert_eq!(
        compile_path(&p0_1_path, &check_opts).status,
        ResultCategory::SafeReject,
        "P0-1: Layer 1 MUST reject unsound dual Vec.at_mut after `x = s + d; d = s`!"
    );

    println!(
        "[B2] PASS: native swap_chained + swap_scaled executed -> exit=42; Proof<i != j> bypass AND P0-1 reassignment aliasing BOTH REJECTED by Layer 1"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// B3: Real `examples/mainline/zui-vlist/` Benchmark + Real `.zil` Source Mutations
// ============================================================================

const ZUI_SEARCH_ZILP: &str = r#"
#model fn wanted(xs: Seq<CatalogItem>, q: String) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}

#lemma wanted_split(a: Seq<CatalogItem>, b: Seq<CatalogItem>, q: String) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases matches_query(head, q) {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}

#protocol OrderedChunks(gen: u64, expected: Seq<i64>, success: bool, abort: bool) {
    var delivered = Seq.empty()
    var finished = false
    var rejected = false
    after[phase=all] on_chunk(g, xs, last) -> ok {
        assert g == gen
        assert !finished && !rejected
        if ok {
            delivered = delivered ++ xs
            assert delivered.is_prefix_of(expected)
            if last {
                assert delivered == expected
                finished = true
            }
        } else {
            rejected = true
        }
    }
    ensures delivered.is_prefix_of(expected)
    ensures success == finished
    ensures success ==> delivered == expected
    ensures !success ==> abort
    ensures_cancel delivered.is_prefix_of(expected) && !finished
}

#spec has_item_prefix_digits {
    no_trap
}

#spec run_chunked_search {
    stable catalog.items
    let want = old(wanted(catalog.items.seq(), req.query))
    ensures on_chunk satisfies OrderedChunks(
        gen: old(req.gen),
        expected: want,
        success: result,
        abort: cancelled || inactive || rejected
    )
    ensures_cancel contribution(metrics.tasks_cancelled) == 1
}
"#;

const ZUI_EVENT_LOOP_ZILP: &str = r#"
#spec apply_search_update {
    ensures result == old(self.is_gen_active(gen))
    ensures self.matches.seq() == old(self.matches.seq()) ++ (if result { old(batch.seq()) } else { [] })
    ensures self.searching == (old(self.searching) && !(result && done))
}
"#;

fn run_zui_source_mutation(
    patched_dir: &Path,
    label: &str,
    rel_file: &str,
    mutate: impl FnOnce(&str) -> String,
) {
    let mdir = unique_temp_dir(&format!("zil_b3_mut_{label}"));
    copy_dir_files(patched_dir, &mdir);
    let target_file = mdir.join(rel_file);
    let orig = fs::read_to_string(&target_file).expect("read target file for mutation");
    let mutated = mutate(&orig);
    assert_ne!(
        orig, mutated,
        "mutation `{label}` must actually modify `{rel_file}`"
    );
    fs::write(&target_file, mutated).expect("write mutated file");

    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };
    let rep = prove_path(&mdir.join("main.zil"), &opts);
    // Mutation must still parse/typecheck (testing Layer-2 detection, not a syntax typo!)
    // and MUST be rejected by Layer-2 verification!
    assert!(
        rep.proved.is_some(),
        "real source mutation `{label}` should compile through Layer 1 so Layer 2 rejects it; diags={:?}",
        rep.diagnostics
    );
    assert!(
        !rep.is_proved(),
        "P0-4: REAL `.zil`/`.zilp` source mutation `{label}` MUST BE REJECTED by Layer 2! verdict={:?}",
        rep.verdict()
    );
    let _ = fs::remove_dir_all(&mdir);
}

#[test]
fn b3_real_zui_bug_detection_and_patched_strict_alethe_proof() {
    let zui_dir = repo_root().join("examples/mainline/zui-vlist");
    let zui_main = zui_dir.join("main.zil");
    assert!(zui_main.is_file(), "real zui-vlist/main.zil must exist");

    // Part A: Same-Obligation Baseline Comparison!
    // Copy UNMODIFIED real ZUI with the EXACT SAME `.zilp` sidecars & L3 `--strict` options as B3-B.
    let unpatched_tmp = unique_temp_dir("zil_b3_unpatched_same_obs");
    copy_dir_files(&zui_dir, &unpatched_tmp);
    fs::write(unpatched_tmp.join("search.zilp"), ZUI_SEARCH_ZILP).expect("write search.zilp");
    fs::write(unpatched_tmp.join("event_loop.zilp"), ZUI_EVENT_LOOP_ZILP)
        .expect("write event_loop.zilp");

    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };

    let raw_rep = prove_path(&unpatched_tmp.join("main.zil"), &strict_opts);
    let raw_proved = raw_rep.proved.as_ref().expect("unpatched ZUI report");
    assert_eq!(
        raw_rep.verdict(),
        Some(ProveVerdict::Failed),
        "unmodified ZUI MUST FAIL on the exact same L3 --strict obligation set!"
    );
    let caught_prefix_overflow = raw_proved
        .trust_ledger
        .failures
        .iter()
        .any(|f| f.obligation.contains("has_item_prefix_digits") && f.phase == "no-trap-arith");
    let caught_empty_catalog = raw_proved
        .trust_ledger
        .failures
        .iter()
        .any(|f| f.obligation.contains("return_ensures") && f.phase == "async-protocol");
    assert!(
        caught_prefix_overflow,
        "L3 --strict MUST catch search.zil:54 `5 + digits.len()` overflow! failures={:?}",
        raw_proved.trust_ledger.failures
    );
    assert!(
        caught_empty_catalog,
        "L3 --strict MUST catch search.zil empty-catalog missing completion via CFG `return_ensures`! failures={:?}",
        raw_proved.trust_ledger.failures
    );
    assert_eq!(
        raw_proved.metrics.program_loc, 1487,
        "unmodified ZUI program_loc must be exact 1487 (never subtracting .zilp!)"
    );
    println!(
        "[B3-A] Unmodified real ZUI (same L3 --strict obligations, program_loc={}): CAUGHT search.zil:54 overflow + empty_catalog_completion ({} failures in {}ms)",
        raw_proved.metrics.program_loc,
        raw_proved.trust_ledger.failures.len(),
        raw_proved.metrics.prove_ms
    );
    let _ = fs::remove_dir_all(&unpatched_tmp);

    // Part B: Patched copy of real ZUI (`examples/mainline/zui-vlist/` untouched!) + exact same `.zilp`
    //         sidecars under FULL L3 `--strict` (`cvc5 --produce-proofs --proof-format-mode=alethe` +
    //         our semantic Alethe verifier)!
    let tmp = unique_temp_dir("zil_b3_patched_zui");
    copy_dir_files(&zui_dir, &tmp);

    let search_path = tmp.join("search.zil");
    let orig_search = fs::read_to_string(&search_path).expect("read copied search.zil");
    let patched_search = orig_search
        .replace(
            "if label_bytes.len() < 5 + digits.len() {",
            "if label_bytes.len() < 5 || label_bytes.len() - 5 < digits.len() {",
        )
        .replace(
            "    while cursor < total {",
            "    if total == 0 {\n        var empty_batch: Vec<i64> = Vec.new()\n        if !on_chunk(gen, empty_batch, true) {\n            aborted = true\n            return false\n        }\n        return true\n    }\n\n    while cursor < total {",
        );
    assert_ne!(orig_search, patched_search, "both ZUI fixes must apply");
    fs::write(&search_path, patched_search).expect("write patched search.zil");
    fs::write(tmp.join("search.zilp"), ZUI_SEARCH_ZILP).expect("write search.zilp");
    fs::write(tmp.join("event_loop.zilp"), ZUI_EVENT_LOOP_ZILP).expect("write event_loop.zilp");

    let patched_main = tmp.join("main.zil");
    let patched_rep = prove_path(&patched_main, &strict_opts);
    let patched_proved = patched_rep.proved.as_ref().expect("patched ZUI report");
    assert_eq!(
        patched_rep.verdict(),
        Some(ProveVerdict::Proved),
        "Patched ZUI with .zilp sidecars MUST pass full L3 --strict (semantic Alethe)! failures={:?}, incomplete={:?}",
        patched_proved.trust_ledger.failures,
        patched_proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status.is_unproved_or_incomplete())
            .collect::<Vec<_>>()
    );
    assert_eq!(patched_rep.sidecar_files.len(), 2);
    assert!(
        patched_proved.trust_ledger.smt_checked_proofs.len() >= 12,
        "expected >= 12 semantic Alethe proof-checked VCs (no_trap + producer + consumer + 3-party), got {}",
        patched_proved.trust_ledger.smt_checked_proofs.len()
    );
    assert_eq!(patched_proved.trust_ledger.smt_trusted_vcs.len(), 0);
    assert_eq!(
        patched_proved
            .trust_ledger
            .count_by_status(ObligationStatus::Truncated),
        0
    );
    assert_eq!(
        patched_proved
            .trust_ledger
            .count_by_status(ObligationStatus::Unsupported),
        0
    );
    assert_eq!(
        patched_proved.metrics.program_loc, 1495,
        "patched ZUI program_loc must be exact 1495 (NOT 1436!)"
    );
    assert_eq!(patched_proved.metrics.spec_loc, 46);
    assert_eq!(patched_proved.metrics.manual_proof_loc, 14);
    assert_eq!(
        patched_proved.metrics.verifier_adapter_loc, 0,
        "generic verifier must require 0 benchmark-specific adapter lines"
    );
    assert_eq!(patched_proved.metrics.unproved_obligations, 0);

    // Normal `zil check` ignores `.zilp` and succeeds cleanly!
    let mut normal_check = CompileOptions::default();
    normal_check.stop_after = Stage::Verify;
    assert_eq!(
        compile_path(&patched_main, &normal_check).status,
        ResultCategory::Success
    );

    println!(
        "[B3-B] Patched ZUI PROVED (L3 --strict semantic Alethe): kernel_lemmas={}, alethe_checked={}, metrics={:?}",
        patched_proved.trust_ledger.kernel_checked_lemmas.len(),
        patched_proved.trust_ledger.smt_checked_proofs.len(),
        patched_proved.metrics
    );

    // Part C: ALL 11 REAL `.zil` / `.zilp` SOURCE-LEVEL MUTATIONS (NO struct-field shortcuts!)
    // 1. Remove empty-catalog guard in `search.zil`
    run_zui_source_mutation(&tmp, "no_empty_done", "search.zil", |s| {
        s.replace(
            "    if total == 0 {\n        var empty_batch: Vec<i64> = Vec.new()\n        if !on_chunk(gen, empty_batch, true) {\n            aborted = true\n            return false\n        }\n        return true\n    }\n\n",
            "",
        )
    });
    // 2. Wrong generation in `is_gen_active(gen + 1u64)` in `search.zil`
    run_zui_source_mutation(&tmp, "wrong_gen_check", "search.zil", |s| {
        s.replacen("is_gen_active(gen)", "is_gen_active(gen + 1u64)", 1)
    });
    // 3. Remove `if cursor < total` guard before `yield_now()` (allows cancel AFTER done=true!)
    run_zui_source_mutation(&tmp, "cancel_after_done", "search.zil", |s| {
        s.replace(
            "        if cursor < total {\n            yield_now()",
            "        if total >= 0 {\n            yield_now()",
        )
    });
    // 4a. Rogue extra `on_chunk` inside `defer { ... }` in real ZUI `search.zil`:
    //     ZIL's Layer-1 async checker already rejects suspending `dyn Fn` inside `defer` (`E-LOOP-CONTROL`)!
    {
        let mdir = unique_temp_dir("zil_b3_mut_defer_l1");
        copy_dir_files(&tmp, &mdir);
        let sp = mdir.join("search.zil");
        let s = fs::read_to_string(&sp).expect("read search.zil");
        let mutated = s.replace(
            "        metrics.tasks_finished += 1\n    }",
            "        let _ = on_chunk(gen, Vec.new(), false)\n        metrics.tasks_finished += 1\n    }",
        );
        fs::write(&sp, mutated).expect("write mutated search.zil");
        let rep = prove_path(&mdir.join("main.zil"), &strict_opts);
        assert!(
            !rep.is_proved() && rep.diagnostics.iter().any(|d| d.code == "E-LOOP-CONTROL"),
            "suspending `on_chunk` in `defer` must be rejected by Layer 1 E-LOOP-CONTROL; diags={:?}",
            rep.diagnostics
        );
        let _ = fs::remove_dir_all(&mdir);
    }
    // 4b. Real `.zil` source mutation with a `with sync` `on_chunk` called inside `defer`
    //     (passes Layer 1 cleanly, MUST be rejected by Layer 2 `no_delivery_in_cleanup`!):
    {
        let sync_defer_src = r#"
fn on_chunk(gen: u64, batch: Vec<i64>, done: bool) -> bool with sync {
    return gen > 0u64 && done && batch.len() >= 0
}

pub fn run_chunked_search(gen: u64) -> bool {
    defer {
        let _ = on_chunk(gen, Vec.new(), false)
    }
    let b: Vec<i64> = Vec.new()
    if !on_chunk(gen, b, true) {
        return false
    }
    return true
}

pub fn main() -> i64 {
    let _ = run_chunked_search(1u64)
    return 0
}
"#;
        let sync_defer_zilp = r#"
#protocol SimpleStream(gen: u64, expected: Seq<i64>, success: bool, abort: bool) {
    var delivered = Seq.empty()
    var finished = false
    var rejected = false
    after[phase=all] on_chunk(g, xs, last) -> ok {
        assert g == gen
        assert !finished && !rejected
        if ok {
            delivered = delivered ++ xs
            if last { finished = true }
        } else {
            rejected = true
        }
    }
    ensures success == finished
}
#spec run_chunked_search {
    ensures on_chunk satisfies SimpleStream(gen: old(gen), expected: [], success: result, abort: rejected)
}
"#;
        let rep = prove_source(
            "b3_sync_defer_on_chunk",
            sync_defer_src,
            Some(sync_defer_zilp),
            &strict_opts,
        );
        let proved = rep.proved.as_ref().unwrap_or_else(|| {
            panic!(
                "sync defer mutation should pass Layer 1; diags={:?}",
                rep.diagnostics
            )
        });
        assert!(
            !rep.is_proved()
                && proved.trust_ledger.failures.iter().any(|f| {
                    f.phase == "async-protocol"
                        && (f.obligation.contains("after_on_chunk")
                            || f.obligation.contains("cancel_edge"))
                }),
            "Layer 2 MUST reject `with sync` `on_chunk` inside `defer`! failures={:?}",
            proved.trust_ledger.failures
        );
    }
    // 5. Corrupt inner loop element `batch.push(item.id)` -> `batch.push(0)` in `search.zil`
    run_zui_source_mutation(&tmp, "corrupt_batch_push", "search.zil", |s| {
        s.replace("batch.push(item.id)", "batch.push(0)")
    });
    // 6. Ignore rejected `on_chunk` return value in `search.zil`
    run_zui_source_mutation(&tmp, "ignore_on_chunk_reject", "search.zil", |s| {
        s.replace(
            "        if !on_chunk(gen, batch, is_done) {\n            aborted = true\n            return false\n        }",
            "        let _ = on_chunk(gen, batch, is_done)",
        )
    });
    // 7. Trivial `return false` producer in `search.zil`
    run_zui_source_mutation(&tmp, "trivial_return_false", "search.zil", |s| {
        s.replace(
            "    if total == 0 {",
            "    return false\n    if total == 0 {",
        )
    });
    // 8. Consumer `apply_search_update` swallows all chunks (`return true`) in `event_loop.zil`
    run_zui_source_mutation(&tmp, "consumer_swallows_chunks", "event_loop.zil", |s| {
        s.replace(
            "        if self.closing || gen != self.query_gen {",
            "        return true\n        if self.closing || gen != self.query_gen {",
        )
    });
    // 9. Consumer `apply_search_update` pushes wrong item `self.matches.push(0)` in `event_loop.zil`
    run_zui_source_mutation(&tmp, "consumer_corrupt_push", "event_loop.zil", |s| {
        s.replace("self.matches.push(id)", "self.matches.push(0)")
    });
    // 10. Consumer `apply_search_update` omits `if done { self.searching = false }` in `event_loop.zil`
    run_zui_source_mutation(&tmp, "consumer_no_clear_searching", "event_loop.zil", |s| {
        s.replace(
            "        if done {\n            self.searching = false\n        }",
            "",
        )
    });
    // 11. Protocol observer mutation: `assert g == gen` -> `assert false` in `search.zilp`
    run_zui_source_mutation(&tmp, "protocol_assert_false", "search.zilp", |s| {
        s.replace("assert g == gen", "assert false")
    });
    // 11b (GPT-6 Round-2): Consumer flips `gen != self.query_gen` -> `gen == self.query_gen`!
    run_zui_source_mutation(&tmp, "consumer_gen_eq_flip", "event_loop.zil", |s| {
        s.replace("gen != self.query_gen", "gen == self.query_gen")
    });
    // 11c (GPT-6 Round-2): Consumer duplicates every item (`self.matches.push(id)` twice)!
    run_zui_source_mutation(&tmp, "consumer_double_push", "event_loop.zil", |s| {
        s.replace(
            "self.matches.push(id)",
            "self.matches.push(id)\n            self.matches.push(id)",
        )
    });
    // 11d (GPT-6 Round-2): Consumer contract mutated to `ensures false`!
    run_zui_source_mutation(&tmp, "consumer_ensures_false", "event_loop.zilp", |s| {
        s.replace(
            "ensures result == old(self.is_gen_active(gen))",
            "ensures false",
        )
    });
    // 11e (GPT-6 Round-2): Protocol `ensures success == finished` mutated to `ensures false`!
    run_zui_source_mutation(&tmp, "protocol_ensures_false", "search.zilp", |s| {
        s.replace("ensures success == finished", "ensures false")
    });
    // 11f (GPT-6 Round-2): Protocol `delivered = delivered ++ xs` mutated to `delivered = delivered`!
    run_zui_source_mutation(&tmp, "protocol_delivered_noop", "search.zilp", |s| {
        s.replace("delivered = delivered ++ xs", "delivered = delivered")
    });
    // 11g (GPT-6 Round-2): Protocol has contradictory `assert g == gen` AND `assert g != gen`!
    run_zui_source_mutation(&tmp, "protocol_contradictory_asserts", "search.zilp", |s| {
        s.replace(
            "assert g == gen",
            "assert g == gen\n        assert g != gen",
        )
    });

    // 12. Scoped 2-Step Domain Stability check: unrelated `stable` AND GPT-6's `stable other.items`
    //     (same leaf field, different object!) MUST BOTH be REJECTED; `stable catalog.items` accepted!
    let mut read_scopes = BTreeSet::new();
    read_scopes.insert("@r0.catalog.items".to_owned());
    let mut host_writes = BTreeSet::new();
    host_writes.insert("@r0.catalog.items".to_owned());

    let fp_none = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: Vec::new(),
    };
    assert!(check_domain_stability(&fp_none, &host_writes).is_err());

    let fp_unrelated = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: vec!["unrelated_obj.other_field".to_owned()],
    };
    assert!(
        check_domain_stability(&fp_unrelated, &host_writes).is_err(),
        "P0-4: unrelated `stable` declaration MUST NOT bypass conflicting `@r0.catalog.items` stability!"
    );

    let fp_same_leaf_other_obj = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: vec!["other.items".to_owned()],
    };
    assert!(
        check_domain_stability(&fp_same_leaf_other_obj, &host_writes).is_err(),
        "P0-4 (GPT-6): `stable other.items` MUST NOT cover `@r0.catalog.items`!"
    );

    let fp_matching = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes,
        has_suspend_point: true,
        explicit_stable_clauses: vec!["catalog.items".to_owned()],
    };
    assert!(check_domain_stability(&fp_matching, &host_writes).is_ok());

    println!(
        "[B3-C] ALL 17 real .zil/.zilp source mutations + scoped stability checks REJECTED/VERIFIED!"
    );
    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// B4: Path-Sensitive `unsafe` + `#ghost linear` + `Drop` & Sound FFI
// ============================================================================

#[test]
fn b4_unsafe_ghost_linear_drop_and_ffi_has_nul() {
    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        ..ProveOptions::default()
    };

    // Valid `File` + explicit external C ABI assumption `#spec c_open_stub` (disclosed in TrustLedger.axioms)
    // + `open_c_path` wrapper proved from `c_open_stub` under L3 `--strict` semantic Alethe!
    let valid_src = r#"
#ghost linear struct FdPerm {
    fd: i32;
}

extern "C" fn c_open_stub(p: i64) -> i32;

#spec c_open_stub {
    requires has_nul(p)
    ensures result >= -1
}

pub struct File {
    pub fd: i32;
    ghost perm: FdPerm;
}

impl File {
    pub fn close(self, flag: bool) -> i32 {
        if flag {
            #ghost consume self.perm
        } else {
            #ghost consume self.perm
        }
        return self.fd
    }
}

pub fn open_c_path(buf: i64, len: i64) -> i32 {
    unsafe {
        return c_open_stub(buf)
    }
}

#spec open_c_path {
    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0
    ensures result >= -1
}

pub fn main() -> i64 {
    let f = File { fd: 3i32, ghost perm: 0 }
    let _ = f.close(true)
    return 0
}
"#;
    let rep_ok = prove_source("b4_valid", valid_src, None, &opts);
    let ok_mod = rep_ok
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("b4 valid proved: diags={:?}", rep_ok.diagnostics));
    assert_eq!(
        rep_ok.verdict(),
        Some(ProveVerdict::Proved),
        "B4 valid mutually-exclusive both-branch consume + sound FFI must prove under strict Alethe! failures={:?}, obligations={:?}",
        ok_mod.trust_ledger.failures,
        ok_mod.trust_ledger.obligations
    );
    assert!(
        ok_mod
            .trust_ledger
            .axioms
            .iter()
            .any(|a| a.name.contains("c_open_stub")),
        "external FFI assumption for c_open_stub MUST be transparently disclosed in TrustLedger.axioms"
    );

    // P0-5 Mutation 1: Single-branch consume (`if flag { #ghost consume self.perm }`, missing else!) -> REJECTED!
    let single_branch = valid_src.replace(
        "        } else {\n            #ghost consume self.perm\n        }",
        "        }",
    );
    assert!(
        !prove_source("b4_single_branch", &single_branch, None, &opts).is_proved(),
        "P0-5: single-branch consume MUST be rejected as leak on else path!"
    );

    // P0-5 Mutation 2: Early return before consume -> REJECTED!
    let early_ret = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        if flag {\n            return -1i32\n        }\n        #ghost consume self.perm",
    );
    assert!(
        !prove_source("b4_early_ret", &early_ret, None, &opts).is_proved(),
        "P0-5: early return before linear ghost consume MUST be rejected!"
    );

    // P0-5 Mutation 3: Double-consume -> REJECTED!
    let double_close = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        #ghost consume self.perm\n        #ghost consume self.perm",
    );
    assert!(
        !prove_source("b4_double_close", &double_close, None, &opts).is_proved(),
        "P0-5: double-consume MUST be rejected!"
    );

    // P0-5 Mutation 4: Unconditional leak -> REJECTED!
    let leak_src = valid_src.replace("#ghost consume self.perm", "");
    assert!(
        !prove_source("b4_leak", &leak_src, None, &opts).is_proved(),
        "P0-5: unconditional linear ghost leak MUST be rejected!"
    );

    // P0-5 Mutation 5: Missing `has_nul(buf)` precondition -> REJECTED!
    let missing_nul = valid_src.replace("has_nul(buf) && ", "");
    assert!(
        !prove_source("b4_missing_nul", &missing_nul, None, &opts).is_proved(),
        "P0-5: missing has_nul(buf) precondition MUST be rejected!"
    );

    // P0-5 Mutation 6: GPT-6 exact counterexample — FFI wrapper with `ensures false` -> REJECTED!
    let ensures_false = valid_src.replace(
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures result >= -1\n}",
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures false\n}",
    );
    assert!(
        !prove_source("b4_ensures_false", &ensures_false, None, &opts).is_proved(),
        "P0-5: FFI wrapper claiming `ensures false` MUST be rejected!"
    );

    // P0-5 Mutation 7: GPT-6 exact counterexample — FFI wrapper with NO `#spec` -> Incomplete (NOT clean!)!
    let no_ffi_spec = valid_src.replace(
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures result >= -1\n}",
        "",
    );
    let rep_unspec = prove_source("b4_no_ffi_spec", &no_ffi_spec, None, &opts);
    let unspec_mod = rep_unspec.proved.as_ref().expect("unspec module");
    assert_eq!(
        rep_unspec.verdict(),
        Some(ProveVerdict::Incomplete),
        "P0-5: unannotated FFI function MUST produce Incomplete verdict (NEVER clean!)"
    );
    assert!(!rep_unspec.is_proved());
    assert!(!unspec_mod.trust_ledger.is_clean());
    assert!(unspec_mod.metrics.unproved_obligations >= 1);

    // P0-5 Mutation 8: Inconsistent `extern "C"` assumption (`ensures false`) -> REJECTED!
    let bad_extern_spec = valid_src.replace(
        "#spec c_open_stub {\n    requires has_nul(p)\n    ensures result >= -1\n}",
        "#spec c_open_stub {\n    requires has_nul(p)\n    ensures false\n}",
    );
    assert!(
        !prove_source("b4_bad_extern_spec", &bad_extern_spec, None, &opts).is_proved(),
        "P0-5: inconsistent extern FFI assumption (`ensures false`) MUST be rejected!"
    );

    // P0-5 Bonus: `defer { #ghost consume self.perm }` settles across early return cleanly!
    let defer_valid = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        defer {\n            #ghost consume self.perm\n        }\n        if flag {\n            return -1i32\n        }",
    );
    let rep_defer = prove_source("b4_defer_valid", &defer_valid, None, &opts);
    assert_eq!(
        rep_defer.verdict(),
        Some(ProveVerdict::Proved),
        "defer linear ghost consume across early return must pass: {:?}",
        rep_defer.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    println!(
        "[B4] PROVED valid mutually-exclusive branch + defer + sound FFI; ALL 8 P0-5 adversarial mutations REJECTED!"
    );
}

// ============================================================================
// B6: Zero-Impact Normal Compilation — Bit-for-Bit Identical LLVM IR & Object
// ============================================================================

#[test]
fn b6_zero_impact_bit_for_bit_identical_llvm_ir_and_object_bytes() {
    let dir_plain = unique_temp_dir("zil_b6_plain");
    let dir_formal = unique_temp_dir("zil_b6_formal");

    let plain_src = r#"
pub struct Counter {
    pub value: i64;
}

pub fn add_checked(a: i64, b: i64) -> i64 {
    return a +% b
}

pub fn main() -> i64 {
    let c = Counter { value: 10 }
    return add_checked(c.value, 32)
}
"#;

    let formal_src = r#"
#ghost linear struct CounterToken {
    id: i64;
}

#model fn spec_sum(x: i64, y: i64) -> i64 {
    x + y
}

#lemma sum_comm(x: i64, y: i64) {
    ensures spec_sum(x, y) == spec_sum(y, x)
    #proof { smt }
}

#protocol CounterProto(v: i64) {
    var seen = 0
    after[phase=all] add_checked(a, b) -> r {
        assert a >= 0
        seen = r
    }
    ensures seen >= 0
}

pub struct Counter {
    pub value: i64;
    ghost tok: CounterToken;
}

#inv Counter {
    self.value >= 0
}

pub fn add_checked(a: i64, b: i64, ghost witness: Proof<a >= 0 && b >= 0>) -> i64 {
    #assert a >= 0
    #proof { smt }
    return a +% b
}

#spec add_checked {
    requires a >= 0 && b >= 0
    ensures result == a + b
}

pub fn main() -> i64 {
    let c = Counter { value: 10, ghost tok: 0 }
    return add_checked(c.value, 32, ghost 0)
}
"#;

    // Also place a deliberately broken `.zilp` next to `formal` to prove normal `zil build`
    // NEVER even reads or parses `.zilp` sidecar files!
    let broken_sidecar = "#axiom forbidden_in_sidecar { ensures false }\nUNPARSEABLE @@@ GARBAGE\n";

    let plain_file = dir_plain.join("prog.zil");
    let formal_file = dir_formal.join("prog.zil");
    fs::write(&plain_file, plain_src).expect("write plain");
    fs::write(&formal_file, formal_src).expect("write formal");
    fs::write(dir_formal.join("prog.zilp"), broken_sidecar).expect("write broken sidecar");

    let emit_plain = dir_plain.join("emit");
    let emit_formal = dir_formal.join("emit");
    fs::create_dir_all(&emit_plain).expect("mkdir emit plain");
    fs::create_dir_all(&emit_formal).expect("mkdir emit formal");

    let mut opts_plain = CompileOptions::default();
    opts_plain.backend = NativeBackend::Clang;
    opts_plain.stop_after = Stage::Build;
    opts_plain.emit_dir = Some(emit_plain.clone());
    opts_plain.output = Some(dir_plain.join("prog_bin"));

    let mut opts_formal = CompileOptions::default();
    opts_formal.backend = NativeBackend::Clang;
    opts_formal.stop_after = Stage::Build;
    opts_formal.emit_dir = Some(emit_formal.clone());
    opts_formal.output = Some(dir_formal.join("prog_bin"));

    let rep_plain = compile_path(&plain_file, &opts_plain);
    let rep_formal = compile_path(&formal_file, &opts_formal);
    assert_eq!(
        rep_plain.status,
        ResultCategory::Success,
        "plain build failed: {:?}",
        rep_plain.diagnostics
    );
    assert_eq!(
        rep_formal.status,
        ResultCategory::Success,
        "formal build failed (must ignore .zilp and erase all formal/ghost items): {:?}",
        rep_formal.diagnostics
    );

    let ll_plain_path = rep_plain.artifacts.get("llvm").expect("plain .ll artifact");
    let ll_formal_path = rep_formal
        .artifacts
        .get("llvm")
        .expect("formal .ll artifact");
    let ll_plain = fs::read_to_string(ll_plain_path).expect("read plain .ll");
    let ll_formal = fs::read_to_string(ll_formal_path).expect("read formal .ll");
    // Normalize only any temporary directory path difference in `source_filename`.
    let norm_plain = ll_plain.replace(&dir_plain.display().to_string(), "<DIR>");
    let norm_formal = ll_formal.replace(&dir_formal.display().to_string(), "<DIR>");
    assert_eq!(
        norm_plain, norm_formal,
        "LLVM IR (.ll) with vs without formal annotations + ghost params/fields + .zilp MUST be bit-for-bit identical!"
    );

    // Compile both `.ll` files with clang `-c -O2` to `.o` object files and verify byte-for-byte identity!
    let obj_plain = dir_plain.join("prog.o");
    let obj_formal = dir_formal.join("prog.o");
    assert!(
        Command::new("clang")
            .args(["-O2", "-c", "-x", "ir"])
            .arg(ll_plain_path)
            .arg("-o")
            .arg(&obj_plain)
            .status()
            .expect("clang plain .o")
            .success()
    );
    assert!(
        Command::new("clang")
            .args(["-O2", "-c", "-x", "ir"])
            .arg(ll_formal_path)
            .arg("-o")
            .arg(&obj_formal)
            .status()
            .expect("clang formal .o")
            .success()
    );
    let bytes_plain = fs::read(&obj_plain).expect("read plain .o");
    let bytes_formal = fs::read(&obj_formal).expect("read formal .o");
    assert_eq!(
        bytes_plain, bytes_formal,
        "Compiled native .o object bytes MUST be 100% bit-for-bit identical!"
    );

    // Execute both binaries and verify identical exit code 42.
    assert_eq!(
        Command::new(dir_plain.join("prog_bin"))
            .status()
            .expect("run plain")
            .code(),
        Some(42)
    );
    assert_eq!(
        Command::new(dir_formal.join("prog_bin"))
            .status()
            .expect("run formal")
            .code(),
        Some(42)
    );

    println!(
        "[B6] PASS: bit-for-bit identical LLVM IR ({} bytes) AND native -O2 .o ({} bytes) with vs without formal specs/ghosts/.zilp!",
        norm_plain.len(),
        bytes_plain.len()
    );

    let _ = fs::remove_dir_all(&dir_plain);
    let _ = fs::remove_dir_all(&dir_formal);
}

fn copy_dir_files(src: &Path, dst: &Path) {
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_file() {
            let target = dst.join(entry.file_name());
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

// ============================================================================
// GPT-6 Round-2 Adversarial Counterexamples (P0-1, P0-2, P0-3, P0-5, P1-1)
// ============================================================================

#[test]
fn p0_round2_gpt6_adversarial_counterexamples() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        ..ProveOptions::default()
    };

    // 1. P0-1: Proof kernel simultaneous capture-avoiding substitution & alpha-rename invariance.
    let bad_capture = r#"
#model fn keep(a: Seq<i64>, b: Seq<i64>) -> Seq<i64> {
    a
}
#lemma wrong(b: Seq<i64>) {
    ensures keep([1] ++ b, []) == [1]
    #proof { refl }
}
pub fn main() -> i64 { return 0 }
"#;
    let r_cap1 = prove_source("r2_p0_1_capture", bad_capture, None, &strict_opts);
    assert_eq!(
        r_cap1.verdict(),
        Some(ProveVerdict::Failed),
        "P0-1: `keep([1] ++ b, []) == [1]` MUST fail!"
    );
    let bad_capture_renamed = bad_capture.replace("b: Seq<i64>) ->", "spare: Seq<i64>) ->");
    let r_cap2 = prove_source(
        "r2_p0_1_capture_renamed",
        &bad_capture_renamed,
        None,
        &strict_opts,
    );
    assert_eq!(
        r_cap2.verdict(),
        Some(ProveVerdict::Failed),
        "P0-1: alpha-renamed `keep` MUST identically fail!"
    );

    // 2. P0-2: Pre-registered obligations — NO formal requirement may ever be silently ignored!
    let assert_false_src = r#"
pub fn main() -> i64 {
    #assert false
    return 0
}
"#;
    let r_af = prove_source("r2_p0_2_assert_false", assert_false_src, None, &strict_opts);
    assert_eq!(
        r_af.verdict(),
        Some(ProveVerdict::Failed),
        "P0-2: `#assert false` MUST fail in strict mode (never 0 obligations -> Proved)!"
    );

    let proof_assert_false_src = r#"
pub fn main() -> i64 {
    #proof { assert false }
    return 0
}
"#;
    let r_paf = prove_source(
        "r2_p0_2_proof_assert_false",
        proof_assert_false_src,
        None,
        &strict_opts,
    );
    assert_eq!(
        r_paf.verdict(),
        Some(ProveVerdict::Failed),
        "P0-2: `#proof {{ assert false }}` MUST fail in strict mode!"
    );

    let inv_outside_loop_src = r#"
pub fn main() -> i64 {
    #invariant false
    return 0
}
"#;
    let r_inv = prove_source(
        "r2_p0_2_inv_outside_loop",
        inv_outside_loop_src,
        None,
        &strict_opts,
    );
    assert_eq!(
        r_inv.verdict(),
        Some(ProveVerdict::Failed),
        "P0-2: `#invariant false` outside loop MUST fail in strict mode!"
    );

    let vec_push_no_alloc_src = r#"
pub fn push_one(v: Vec<i64>~) -> i64 {
    v.push(1)
    return v.len()
}
#spec push_one {
    no_alloc
    no_oom
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    return push_one(v~)
}
"#;
    let r_na = prove_source(
        "r2_p0_2_vec_push_no_alloc",
        vec_push_no_alloc_src,
        None,
        &strict_opts,
    );
    assert_eq!(
        r_na.verdict(),
        Some(ProveVerdict::Failed),
        "P0-2: `Vec.push` with `no_alloc`/`no_oom` MUST fail in strict mode!"
    );

    // 3. P0-3: Exact ZIL machine integer semantics (truncating toward zero + signed MIN/-1 trap)!
    let trunc_ok_src = r#"
pub fn div_neg() -> i64 { return -3 / 2 }
#spec div_neg { ensures result == -1 }
pub fn rem_neg() -> i64 { return -3 % 2 }
#spec rem_neg { ensures result == -1 }
pub fn main() -> i64 { return div_neg() + rem_neg() }
"#;
    let r_tok = prove_source("r2_p0_3_trunc_ok", trunc_ok_src, None, &strict_opts);
    assert_eq!(
        r_tok.verdict(),
        Some(ProveVerdict::Proved),
        "P0-3: `-3 / 2 == -1` and `-3 % 2 == -1` MUST be PROVED! failures={:?}",
        r_tok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let euc_div_bad_src = r#"
pub fn div_neg() -> i64 { return -3 / 2 }
#spec div_neg { ensures result == -2 }
pub fn main() -> i64 { return div_neg() }
"#;
    assert_eq!(
        prove_source("r2_p0_3_euc_div_bad", euc_div_bad_src, None, &strict_opts).verdict(),
        Some(ProveVerdict::Failed),
        "P0-3: Euclidean `-3 / 2 == -2` MUST be REJECTED!"
    );

    let euc_rem_bad_src = r#"
pub fn rem_neg() -> i64 { return -3 % 2 }
#spec rem_neg { ensures result == 1 }
pub fn main() -> i64 { return rem_neg() }
"#;
    assert_eq!(
        prove_source("r2_p0_3_euc_rem_bad", euc_rem_bad_src, None, &strict_opts).verdict(),
        Some(ProveVerdict::Failed),
        "P0-3: Euclidean `-3 % 2 == 1` MUST be REJECTED!"
    );

    let min_div_neg1_src = r#"
pub fn div_checked(a: i64, b: i64) -> i64 {
    if b == 0 {
        return 0
    }
    return a / b
}
#spec div_checked {
    no_trap
}
pub fn main() -> i64 { return div_checked(10, 2) }
"#;
    assert_eq!(
        prove_source("r2_p0_3_min_div_neg1", min_div_neg1_src, None, &strict_opts).verdict(),
        Some(ProveVerdict::Failed),
        "P0-3: `a / b` guarded only by `b != 0` MUST fail `no_trap` due to `i64::MIN / -1`!"
    );

    // 4. P0-5: FFI call-site argument binding and return-value binding!
    let ffi_wrong_arg_src = r#"
extern "C" fn c_open_stub(p: i64) -> i32;
#spec c_open_stub {
    requires has_nul(p)
    ensures result >= -1
}
pub fn open_c_path(buf: i64, len: i64) -> i32 {
    unsafe {
        return c_open_stub(len)
    }
}
#spec open_c_path {
    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0
    ensures result >= -1
}
pub fn main() -> i64 { return 0 }
"#;
    assert_eq!(
        prove_source(
            "r2_p0_5_ffi_wrong_arg",
            ffi_wrong_arg_src,
            None,
            &strict_opts
        )
        .verdict(),
        Some(ProveVerdict::Failed),
        "P0-5: passing `len` instead of `buf` to `c_open_stub` MUST be REJECTED!"
    );

    let ffi_discard_ret_src = r#"
extern "C" fn c_open_stub(p: i64) -> i32;
#spec c_open_stub {
    requires has_nul(p)
    ensures result >= -1
}
pub fn open_c_path(buf: i64, len: i64) -> i32 {
    unsafe {
        let _ = c_open_stub(buf)
        return -2i32
    }
}
#spec open_c_path {
    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0
    ensures result >= -1
}
pub fn main() -> i64 { return 0 }
"#;
    assert_eq!(
        prove_source(
            "r2_p0_5_ffi_discard_ret",
            ffi_discard_ret_src,
            None,
            &strict_opts
        )
        .verdict(),
        Some(ProveVerdict::Failed),
        "P0-5: discarding `c_open_stub(buf)` and returning `-2i32` MUST be REJECTED!"
    );

    // 5. P1-1: Lean 4 multi-`ensures`, `exists` quantifier fidelity, and L4 fail-closed on 0 theorems!
    let lean_export_dir = unique_temp_dir("zil_r2_p1_lean_fidelity");
    let multi_ens_exists_src = r#"
#lemma multi_and_exists(x: i64) {
    ensures x == x
    ensures exists y: i64 => y == x
    #proof { smt }
}
pub fn main() -> i64 { return 0 }
"#;
    let parsed = zil_syntax::parse(&zil_base::SourceUnit::new(
        zil_base::FileId(0),
        zil_base::ModuleId(0),
        "multi_and_exists.zil",
        multi_ens_exists_src,
    ));
    assert!(parsed.diagnostics.is_empty(), "parse multi_and_exists");
    let sm =
        lower_spec_module("multi_and_exists", &parsed.module, &[]).expect("lower multi_and_exists");
    let exported = zil_prove::lean_comparator::export_lean_module(&sm, &lean_export_dir)
        .expect("export Lean theorems for multi_and_exists");
    assert_eq!(exported.len(), 1);
    let lean_code = fs::read_to_string(&exported[0].file_path).expect("read exported .lean");
    assert!(
        lean_code.contains("∧"),
        "P1-1: multi-ensures lemma MUST conjoin ALL ensures with `∧`: {lean_code}"
    );
    assert!(
        lean_code.contains("∃"),
        "P1-1: `exists` quantifier MUST export as `∃` (never `∀`): {lean_code}"
    );
    assert!(
        !lean_code.contains("∀ (y"),
        "P1-1: `exists y` MUST NOT be translated to `∀ (y`: {lean_code}"
    );
    let smt_exists = zil_prove::smt::encode_formal_expr_smt(&sm.lemmas[0].ensures[1]);
    assert!(
        smt_exists.starts_with("(exists "),
        "P1-1: `exists` quantifier MUST translate to `(exists ...)` in SMT, got: {smt_exists}"
    );

    // L4 `--mode lean` on module with ONLY `#spec` (0 `#lemma`s exported) MUST return Incomplete (NOT Proved)!
    let spec_only_src = r#"
pub fn add1(x: i64) -> i64 { return x + 1 }
#spec add1 {
    requires x >= 0 && x < 1000
    ensures result == x + 1
}
pub fn main() -> i64 { return add1(5) }
"#;
    let mut lean_opts = ProveCliOptions::default();
    lean_opts.prove = ProveOptions {
        level: VerificationLevel::Lean,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: Some(lean_export_dir.clone()),
        ..ProveOptions::default()
    };
    let r_l4_zero = prove_source("r2_p1_l4_zero_lemmas", spec_only_src, None, &lean_opts);
    assert_eq!(
        r_l4_zero.verdict(),
        Some(ProveVerdict::Incomplete),
        "P1-1: L4 `--mode lean` with 0 exported Lean theorems MUST return Incomplete (NEVER Proved)!"
    );
    let _ = fs::remove_dir_all(&lean_export_dir);

    println!(
        "[R2-ADV] ALL GPT-6 Round-2 adversarial counterexamples (P0-1/2/3/5 + P1-1) VERIFIED/REJECTED!"
    );
}

// ============================================================================
// B7 (P1-2): Brand-New Independent Async Protocol (`PagedStream`) —
//            ZERO Rust Verifier Modifications!
// ============================================================================

const PAGED_STREAM_ZIL: &str = r#"
pub struct Record {
    pub seq_no: i64;
    pub payload: i64;
}

pub struct StreamSource {
    pub records: Vec<Record>;
}

pub struct StreamStats {
    pub loads_started: i64;
    pub loads_cancelled: i64;
    pub loads_completed: i64;
}

pub struct PageSink {
    pub active_stream: u64;
    pub shutting_down: bool;
    pub loading: bool;
    pub stale_dropped: i64;
    pub collected: Vec<i64>;
}

impl PageSink {
    pub fn is_stream_open(self^, sid: u64) -> bool with sync {
        return !self.shutting_down && self.active_stream == sid
    }

    pub fn accept_page(
        self~,
        sid: u64,
        page: Vec<i64>,
        eof: bool,
    ) -> bool {
        if self.shutting_down || sid != self.active_stream {
            self.stale_dropped += 1
            return false
        }
        var k: i64 = 0
        while k < page.len() {
            let val: i64 = page.at(k).*
            self.collected.push(val)
            k += 1
        }
        if eof {
            self.loading = false
        }
        return true
    }
}

pub fn load_all_pages<@w, @a>(
    stream_id: u64,
    src: StreamSource@a,
    is_stream_open: (dyn Fn^(u64) -> bool)@w,
    emit_page: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w,
    stats: StreamStats@w,
    page_size: i64,
) -> bool {
    stats.loads_started += 1
    var stopped: bool = false
    defer {
        if stopped || is_cancelled() {
            stats.loads_cancelled += 1
        }
        stats.loads_completed += 1
    }

    let count = src.records.len()
    let stride = if page_size > 0 { page_size } else { 64 }
    var pos: i64 = 0

    if count == 0 {
        var empty_page: Vec<i64> = Vec.new()
        if !emit_page(stream_id, empty_page, true) {
            stopped = true
            return false
        }
        return true
    }

    while pos < count {
        if is_cancelled() || !is_stream_open(stream_id) {
            stopped = true
            return false
        }

        let limit = if pos + stride < count { pos + stride } else { count }
        var page: Vec<i64> = Vec.new()
        var j = pos
        while j < limit {
            let rec = src.records.at(j)
            page.push(rec.seq_no)
            j += 1
        }

        if is_cancelled() || !is_stream_open(stream_id) {
            stopped = true
            return false
        }

        let is_eof = limit == count
        if !emit_page(stream_id, page, is_eof) {
            stopped = true
            return false
        }

        pos = limit
        if pos < count {
            yield_now()
        }
    }

    return true
}

pub fn main() -> i64 {
    return 0
}
"#;

const PAGED_STREAM_ZILP: &str = r#"
#model fn expected_seq_nos(rs: Seq<Record>) -> Seq<i64> {
    rs.map(r => r.seq_no)
}

#lemma expected_seq_nos_split(a: Seq<Record>, b: Seq<Record>) {
    ensures expected_seq_nos(a ++ b) == expected_seq_nos(a) ++ expected_seq_nos(b)
    #proof {
        induct a {
            base: { refl }
            step: { ih(tail) }
        }
    }
}

#protocol PagedStream(sid: u64, expected_pages: Seq<i64>, ok_done: bool, aborted: bool) {
    var received = Seq.empty()
    var closed = false
    var failed = false
    after[phase=all] emit_page(s, pg, eof) -> accepted {
        assert s == sid
        assert !closed && !failed
        if accepted {
            received = received ++ pg
            assert received.is_prefix_of(expected_pages)
            if eof {
                assert received == expected_pages
                closed = true
            }
        } else {
            failed = true
        }
    }
    ensures received.is_prefix_of(expected_pages)
    ensures ok_done == closed
    ensures ok_done ==> received == expected_pages
    ensures !ok_done ==> aborted
    ensures_cancel received.is_prefix_of(expected_pages) && !closed
}

#spec load_all_pages {
    stable src.records
    let want = old(expected_seq_nos(src.records.seq()))
    ensures emit_page satisfies PagedStream(
        sid: old(stream_id),
        expected_pages: want,
        ok_done: result,
        aborted: cancelled || inactive || rejected
    )
    ensures_cancel contribution(stats.loads_cancelled) == 1
}

#spec accept_page {
    ensures result == old(self.is_stream_open(sid))
    ensures self.collected.seq() == old(self.collected.seq()) ++ (if result { old(page.seq()) } else { [] })
    ensures self.loading == (old(self.loading) && !(result && eof))
}
"#;

#[test]
fn b7_reusable_async_paged_stream_zero_rust_changes() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    // 1. Valid independent async `PagedStream` (producer + consumer + lemma) MUST PROVE
    //    under FULL L3 `--strict` (cvc5 + semantic Alethe) with ZERO Rust adapter code!
    let rep = prove_source(
        "b7_paged_stream",
        PAGED_STREAM_ZIL,
        Some(PAGED_STREAM_ZILP),
        &strict_opts,
    );
    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "B7 PagedStream must pass Layer 1; diags={:?}",
            rep.diagnostics
        )
    });
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Proved),
        "B7 PagedStream MUST be PROVED under full L3 --strict! failures={:?}, incomplete={:?}",
        proved.trust_ledger.failures,
        proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status.is_unproved_or_incomplete())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        proved.metrics.verifier_adapter_loc, 0,
        "B7 PagedStream must require 0 verifier adapter LOC"
    );
    assert_eq!(proved.trust_ledger.smt_trusted_vcs.len(), 0);
    assert!(
        proved.trust_ledger.smt_checked_proofs.len() >= 10,
        "expected >= 10 semantic Alethe proof-checked VCs for PagedStream, got {}",
        proved.trust_ledger.smt_checked_proofs.len()
    );

    // 2. Seven real `.zil`/`.zilp` source mutations on `PagedStream` MUST ALL be REJECTED!
    let mutations: [(&str, bool, &str, &str); 7] = [
        (
            "wrong_stream_id",
            false,
            "is_stream_open(stream_id)",
            "is_stream_open(stream_id + 1u64)",
        ),
        (
            "missing_empty_eof",
            false,
            "    if count == 0 {\n        var empty_page: Vec<i64> = Vec.new()\n        if !emit_page(stream_id, empty_page, true) {\n            stopped = true\n            return false\n        }\n        return true\n    }\n",
            "",
        ),
        (
            "cancel_after_eof",
            false,
            "        if pos < count {\n            yield_now()",
            "        if count >= 0 {\n            yield_now()",
        ),
        (
            "protocol_received_noop",
            true,
            "received = received ++ pg",
            "received = received",
        ),
        (
            "protocol_ensures_false",
            true,
            "ensures ok_done == closed",
            "ensures false",
        ),
        (
            "sink_double_push",
            false,
            "self.collected.push(val)",
            "self.collected.push(val)\n            self.collected.push(val)",
        ),
        (
            "sink_flip_sid_cmp",
            false,
            "sid != self.active_stream",
            "sid == self.active_stream",
        ),
    ];

    for (label, mutate_zilp, from, to) in mutations {
        let (zil, zilp) = if mutate_zilp {
            let m = PAGED_STREAM_ZILP.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZILP, "B7 mutation `{label}` must apply");
            (PAGED_STREAM_ZIL.to_owned(), m)
        } else {
            let m = PAGED_STREAM_ZIL.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZIL, "B7 mutation `{label}` must apply");
            (m, PAGED_STREAM_ZILP.to_owned())
        };
        let mrep = prove_source(&format!("b7_mut_{label}"), &zil, Some(&zilp), &strict_opts);
        assert!(
            !mrep.is_proved(),
            "B7 PagedStream mutation `{label}` MUST be REJECTED! verdict={:?}",
            mrep.verdict()
        );
    }

    println!(
        "[B7] Reusable async `PagedStream` PROVED (L3 --strict semantic Alethe, alethe_checked={}, verifier_adapter_loc=0) + ALL 7 real source mutations REJECTED!",
        proved.trust_ledger.smt_checked_proofs.len()
    );
}

// ============================================================================
// B8: Three Structurally Distinct Protocols Verified With ZERO Rust Changes
//   - B8a: Counting protocol (`CountPages`: 0 params, 1 Int ghost, 1 handler)
//   - B8b: Request-Response protocol (`RequestResponse`: 2 params, 3 Int ghosts, 2 handlers)
//   - B8c: Resource Lifecycle protocol (`OpenUseClose`: 0 params, 2 Int ghosts, 3 handlers + loop)
// ============================================================================

#[test]
fn b8_three_structurally_distinct_protocols_zero_rust_changes() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    // --- B8a: Counting protocol (`CountPages`) ---
    let count_zil = r#"
pub struct Item { pub id: i64; }

pub fn emit_all<@w>(
    xs: Vec<Item>,
    emit_page: (dyn Fn^(Vec<i64>) -> bool)@w,
) -> bool {
    var pos: i64 = 0
    let n = xs.len()
    if n == 0 {
        var empty: Vec<i64> = Vec.new()
        if !emit_page(empty) { return false }
        return true
    }
    while pos < n {
        var pg: Vec<i64> = Vec.new()
        let it = xs.at(pos)
        pg.push(it.id)
        if !emit_page(pg) { return false }
        pos += 1
    }
    return true
}

pub fn main() -> i64 { return 0 }
"#;
    let count_zilp = r#"
#protocol CountPages() {
    var count = 0
    after[phase=all] emit_page(pg) -> accepted {
        count = count + 1
    }
    ensures count >= 1
}

#spec emit_all {
    ensures emit_page satisfies CountPages()
}
"#;
    let rep_a = prove_source("b8a_count_pages", count_zil, Some(count_zilp), &strict_opts);
    let proved_a = rep_a.proved.as_ref().expect("B8a must pass Layer 1");
    assert_eq!(
        rep_a.verdict(),
        Some(ProveVerdict::Proved),
        "B8a CountPages MUST PROVE under --strict Alethe! failures={:?}",
        proved_a.trust_ledger.failures
    );
    // Mutation: omit the empty-input emit_page call => `count == 0 < 1` MUST fail!
    let count_mut = count_zil.replacen(
        "    if n == 0 {\n        var empty: Vec<i64> = Vec.new()\n        if !emit_page(empty) { return false }\n        return true\n    }\n",
        "",
        1,
    );
    assert_ne!(count_mut, count_zil);
    let rep_a_mut = prove_source("b8a_count_mut", &count_mut, Some(count_zilp), &strict_opts);
    assert!(
        !rep_a_mut.is_proved(),
        "B8a mutation omitting empty emit_page MUST be REJECTED! verdict={:?}",
        rep_a_mut.verdict()
    );

    // --- B8b: Request-Response protocol (`RequestResponse`: 2 distinct handlers!) ---
    let rpc_zil = r#"
pub fn dispatch_rpc<@w>(
    req_id: u64,
    send_req: (dyn Fn^(u64) -> bool)@w,
    send_resp: (dyn Fn^(u64, i64) -> bool)@w,
) -> bool {
    if !send_req(req_id) {
        return false
    }
    if !send_resp(req_id, 200) {
        return false
    }
    return true
}

pub fn main() -> i64 { return 0 }
"#;
    let rpc_zilp = r#"
#protocol RequestResponse(expected_id: u64, replied: bool) {
    var reqs = 0
    var resps = 0
    var last_req_id = 0
    after[phase=all] send_req(id) -> accepted {
        assert reqs == 0 && resps == 0
        assert id == expected_id
        if accepted {
            reqs = reqs + 1
            last_req_id = id
        }
    }
    after[phase=all] send_resp(id, code) -> accepted {
        assert reqs == 1 && resps == 0
        assert id == last_req_id
        if accepted {
            resps = resps + 1
        }
    }
    ensures resps <= reqs
    ensures resps <= 1
    ensures replied == (resps == 1)
}

#spec dispatch_rpc {
    ensures send_req satisfies RequestResponse(
        expected_id: old(req_id),
        replied: result
    )
}
"#;
    let rep_b = prove_source("b8b_req_resp", rpc_zil, Some(rpc_zilp), &strict_opts);
    let proved_b = rep_b.proved.as_ref().expect("B8b must pass Layer 1");
    assert_eq!(
        rep_b.verdict(),
        Some(ProveVerdict::Proved),
        "B8b RequestResponse MUST PROVE under --strict Alethe! failures={:?}",
        proved_b.trust_ledger.failures
    );
    let rpc_mutations: [(&str, &str, &str); 4] = [
        (
            "double_response",
            "    return true",
            "    let _ = send_resp(req_id, 200)\n    return true",
        ),
        (
            "wrong_resp_id",
            "send_resp(req_id, 200)",
            "send_resp(req_id + 1u64, 200)",
        ),
        (
            "missing_response_returns_true",
            "    if !send_resp(req_id, 200) {\n        return false\n    }\n",
            "",
        ),
        (
            "resp_before_req",
            "    if !send_req(req_id) {",
            "    let _ = send_resp(req_id, 200)\n    if !send_req(req_id) {",
        ),
    ];
    for (label, from, to) in rpc_mutations {
        let m = rpc_zil.replacen(from, to, 1);
        assert_ne!(m, rpc_zil, "B8b mutation `{label}` must apply");
        let mr = prove_source(
            &format!("b8b_mut_{label}"),
            &m,
            Some(rpc_zilp),
            &strict_opts,
        );
        assert!(
            !mr.is_proved(),
            "B8b RequestResponse mutation `{label}` MUST be REJECTED! verdict={:?}",
            mr.verdict()
        );
    }

    // --- B8c: Resource Lifecycle protocol (`OpenUseClose`: 3 distinct handlers + loop!) ---
    let res_zil = r#"
pub fn run_lifecycle<@w>(
    n: i64,
    open_res: (dyn Fn^() -> bool)@w,
    use_res: (dyn Fn^() -> bool)@w,
    close_res: (dyn Fn^() -> bool)@w,
) -> bool {
    if !open_res() {
        return false
    }
    var i: i64 = 0
    while i < n {
        let _ = use_res()
        i += 1
    }
    let _ = close_res()
    return true
}

pub fn main() -> i64 { return 0 }
"#;
    let res_zilp = r#"
#protocol OpenUseClose() {
    var state = 0
    var uses = 0
    after[phase=all] open_res() -> ok {
        assert state == 0
        if ok {
            state = 1
        }
    }
    after[phase=all] use_res() -> ok {
        assert state == 1
        uses = uses + 1
    }
    after[phase=all] close_res() -> ok {
        assert state == 1
        state = 2
    }
    ensures state == 0 || state == 2
}

#spec run_lifecycle {
    ensures open_res satisfies OpenUseClose()
}
"#;
    let rep_c = prove_source("b8c_open_use_close", res_zil, Some(res_zilp), &strict_opts);
    let proved_c = rep_c.proved.as_ref().expect("B8c must pass Layer 1");
    assert_eq!(
        rep_c.verdict(),
        Some(ProveVerdict::Proved),
        "B8c OpenUseClose MUST PROVE under --strict Alethe! failures={:?}",
        proved_c.trust_ledger.failures
    );
    let res_mutations: [(&str, &str, &str); 4] = [
        (
            "use_before_open",
            "    if !open_res() {",
            "    let _ = use_res()\n    if !open_res() {",
        ),
        ("missing_close", "    let _ = close_res()\n", ""),
        (
            "double_close",
            "    let _ = close_res()",
            "    let _ = close_res()\n    let _ = close_res()",
        ),
        (
            "use_after_close",
            "    let _ = close_res()",
            "    let _ = close_res()\n    let _ = use_res()",
        ),
    ];
    for (label, from, to) in res_mutations {
        let m = res_zil.replacen(from, to, 1);
        assert_ne!(m, res_zil, "B8c mutation `{label}` must apply");
        let mr = prove_source(
            &format!("b8c_mut_{label}"),
            &m,
            Some(res_zilp),
            &strict_opts,
        );
        assert!(
            !mr.is_proved(),
            "B8c OpenUseClose mutation `{label}` MUST be REJECTED! verdict={:?}",
            mr.verdict()
        );
    }

    println!(
        "[B8] 3 structurally distinct protocols PROVED under --strict Alethe with ZERO Rust changes: CountPages ({} VCs), RequestResponse ({} VCs), OpenUseClose ({} VCs) + ALL 9 mutations REJECTED!",
        proved_a.trust_ledger.smt_checked_proofs.len(),
        proved_b.trust_ledger.smt_checked_proofs.len(),
        proved_c.trust_ledger.smt_checked_proofs.len(),
    );
}

// ============================================================================
// B9: GPT-6 Round-3 Adversarial Counterexamples (P0-1 through P0-6)
// ============================================================================

#[test]
fn p0_round3_gpt6_adversarial_counterexamples() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    // 1. P0-1: Order-independent qualified method contract binding (`Second.score` vs `First.score`)!
    let qualified_order_1 = r#"
pub struct First { pub v: i64; }
pub struct Second { pub v: i64; }
impl First { pub fn score(self^) -> i64 { return 0 } }
impl Second { pub fn score(self^) -> i64 { return 1 } }
pub fn main() -> i64 { return 0 }
"#;
    let qualified_order_2 = r#"
pub struct Second { pub v: i64; }
pub struct First { pub v: i64; }
impl Second { pub fn score(self^) -> i64 { return 1 } }
impl First { pub fn score(self^) -> i64 { return 0 } }
pub fn main() -> i64 { return 0 }
"#;
    let spec_wrong = "#spec Second.score { ensures result == 0 }\n";
    let spec_right = "#spec Second.score { ensures result == 1 }\n";
    for (tag, src) in [("order1", qualified_order_1), ("order2", qualified_order_2)] {
        assert!(
            !prove_source(
                &format!("r3_qual_wrong_{tag}"),
                src,
                Some(spec_wrong),
                &strict_opts
            )
            .is_proved(),
            "P0-1: `Second.score` ensures result == 0 MUST FAIL in {tag}!"
        );
        assert_eq!(
            prove_source(
                &format!("r3_qual_right_{tag}"),
                src,
                Some(spec_right),
                &strict_opts
            )
            .verdict(),
            Some(ProveVerdict::Proved),
            "P0-1: `Second.score` ensures result == 1 MUST PROVE in {tag}!"
        );
    }

    // 2. P0-2: `#assert false` inside `match` arm and inside closure MUST be registered & rejected!
    let inline_match = r#"
pub fn check_match(x: i64) -> i64 {
    match x {
        0 => {
            #assert false
            return 0
        }
        _ => { return 1 }
    }
}
pub fn main() -> i64 { return check_match(0) }
"#;
    assert!(
        !prove_source("r3_inline_match", inline_match, None, &strict_opts).is_proved(),
        "P0-2: `#assert false` inside `match` arm MUST FAIL!"
    );

    let inline_closure = r#"
pub fn main() -> i64 {
    let f = |x: i64| -> i64 {
        #assert false
        return x
    }
    return f(1)
}
"#;
    assert!(
        !prove_source("r3_inline_closure", inline_closure, None, &strict_opts).is_proved(),
        "P0-2: `#assert false` inside closure MUST FAIL!"
    );

    // 3. P0-3: Handlerless protocol `#protocol Test() { ensures false }` MUST NEVER pass with 0 VCs!
    let handlerless_base = r#"
pub fn post<@w>(emit: (dyn Fn^(i64) -> bool)@w) -> bool { return true }
pub fn main() -> i64 { return 0 }
"#;
    let handlerless_false =
        "#protocol Test() { ensures false }\n#spec post { ensures emit satisfies Test() }\n";
    let handlerless_true =
        "#protocol Test() { ensures true }\n#spec post { ensures emit satisfies Test() }\n";
    assert!(
        !prove_source(
            "r3_handlerless_false",
            handlerless_base,
            Some(handlerless_false),
            &strict_opts
        )
        .is_proved(),
        "P0-3: handlerless `#protocol Test() {{ ensures false }}` MUST FAIL!"
    );
    assert_eq!(
        prove_source(
            "r3_handlerless_true",
            handlerless_base,
            Some(handlerless_true),
            &strict_opts
        )
        .verdict(),
        Some(ProveVerdict::Proved),
        "P0-3: handlerless `#protocol Test() {{ ensures true }}` MUST PROVE!"
    );

    // 4. P0-4 + P0-5 + P0-6: ALL 15 additional GPT-6 Round-3 B7 mutations (loop + stream + protocol)!
    let r3_b7_mutations: [(&str, bool, &str, &str); 15] = [
        (
            "payload",
            false,
            "page.push(rec.seq_no)",
            "page.push(rec.payload)",
        ),
        ("index0", false, "src.records.at(j)", "src.records.at(0)"),
        (
            "double",
            false,
            "page.push(rec.seq_no)",
            "page.push(rec.seq_no)\n            page.push(rec.seq_no)",
        ),
        (
            "never_eof",
            false,
            "let is_eof = limit == count",
            "let is_eof = false",
        ),
        (
            "sink_stride2",
            false,
            "self.collected.push(val)",
            "self.collected.push(val)\n            k += 1",
        ),
        (
            "sink_short",
            false,
            "while k < page.len() {",
            "while k < page.len() - 1 {",
        ),
        (
            "sink_write",
            false,
            "self.collected.push(val)",
            "self.collected.push(val)\n            self.loading = false",
        ),
        ("model_field", true, "r => r.seq_no", "r => r.payload"),
        ("wrong_result", true, "ok_done: result", "ok_done: !result"),
        (
            "wrong_expected",
            true,
            "expected_pages: want",
            "expected_pages: []",
        ),
        (
            "wrong_abort",
            true,
            "aborted: cancelled || inactive || rejected",
            "aborted: false",
        ),
        (
            "reject_assert",
            true,
            "failed = true",
            "assert false\n            failed = true",
        ),
        (
            "empty_assert",
            true,
            "if accepted {",
            "if accepted {\n            assert pg.len() > 0",
        ),
        (
            "second_observer",
            true,
            "    ensures received.is_prefix_of",
            "    after[phase=all] emit_page(s, pg, eof) -> accepted {\n        assert s != sid\n    }\n    ensures received.is_prefix_of",
        ),
        (
            "start_closed",
            true,
            "var closed = false",
            "var closed = true",
        ),
    ];
    for (label, mutate_zilp, from, to) in r3_b7_mutations {
        let (zil, zilp) = if mutate_zilp {
            let m = PAGED_STREAM_ZILP.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZILP, "R3 B7 mutation `{label}` must apply");
            (PAGED_STREAM_ZIL.to_owned(), m)
        } else {
            let m = PAGED_STREAM_ZIL.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZIL, "R3 B7 mutation `{label}` must apply");
            (m, PAGED_STREAM_ZILP.to_owned())
        };
        let mr = prove_source(&format!("r3_b7_{label}"), &zil, Some(&zilp), &strict_opts);
        assert!(
            !mr.is_proved(),
            "R3 B7 mutation `{label}` MUST be REJECTED! verdict={:?}",
            mr.verdict()
        );
    }

    println!(
        "[R3-ADV] ALL GPT-6 Round-3 P0 adversarial counterexamples (qualified binding, match/closure formals, handlerless protocol, 3 loop mutations, 12 stream/protocol mutations) VERIFIED/REJECTED!"
    );
}

#[test]
fn p0_round4_gpt6_adversarial_and_general_protocols() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };

    // ------------------------------------------------------------------------
    // P0-1: Protocol expressions MUST fail-closed (ZERO `_ => "true"` fallback);
    // false quantifiers `forall x: i64, x == 0` & `exists x: i64, x != x` MUST be REJECTED!
    // ------------------------------------------------------------------------
    let p0_1_src = r#"
pub fn ping_once<@w>(ping: (dyn Fn^() -> bool)@w) -> bool {
    let _ = ping()
    return true
}
"#;
    for (label, ens_clause, expect_proved) in [
        ("true", "ensures true", true),
        ("false", "ensures false", false),
        ("forall_false", "ensures forall x: i64, x == 0", false),
        ("exists_false", "ensures exists x: i64, x != x", false),
    ] {
        let zilp = format!(
            r#"
#protocol P1Proto() {{
    var calls = 0
    after[phase=all] ping() -> ok {{
        calls = calls + 1
    }}
    {ens_clause}
}}
#spec ping_once {{
    ensures ping satisfies P1Proto()
}}
"#
        );
        let rep = prove_source(&format!("r4_p01_{label}"), p0_1_src, Some(&zilp), &z3_opts);
        assert!(
            rep.proved.is_some(),
            "R4 P0-1 `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R4 P0-1 `{label}` expected proved={expect_proved}, got verdict={:?}",
            rep.verdict()
        );
    }

    // ------------------------------------------------------------------------
    // P0-2: Non-idempotent loop field updates (`self.flag = !self.flag`) MUST NOT
    // reuse single-iteration result for arbitrary non-empty loops; idempotent (`self.flag = false`) PROVES!
    // ------------------------------------------------------------------------
    let p0_2_flip_src = r#"
pub struct Toggle {
    pub flag: bool,
}
impl Toggle {
    pub fn flip_all(self~, xs: Vec<i64>^) {
        var i = 0
        while i < xs.len() {
            self.flag = !self.flag
            i += 1
        }
    }
    pub fn clear_all(self~, xs: Vec<i64>^) {
        var i = 0
        while i < xs.len() {
            self.flag = false
            i += 1
        }
    }
}
"#;
    let p0_2_flip_bad = r#"
#spec Toggle.flip_all {
    ensures old(xs.seq()).len() > 0 ==> self.flag == !old(self.flag)
}
"#;
    let r_p02_bad = prove_source(
        "r4_p02_flip_non_idempotent",
        p0_2_flip_src,
        Some(p0_2_flip_bad),
        &strict_opts,
    );
    assert!(
        r_p02_bad.proved.is_some() && !r_p02_bad.is_proved(),
        "R4 P0-2: non-idempotent `self.flag = !self.flag` MUST be REJECTED! verdict={:?}",
        r_p02_bad.verdict()
    );
    let p0_2_clear_ok = r#"
#spec Toggle.clear_all {
    ensures old(xs.seq()).len() > 0 ==> !self.flag
}
"#;
    let r_p02_ok = prove_source(
        "r4_p02_clear_idempotent",
        p0_2_flip_src,
        Some(p0_2_clear_ok),
        &strict_opts,
    );
    assert!(
        r_p02_ok.is_proved(),
        "R4 P0-2: idempotent `self.flag = false` MUST PROVE under --strict! verdict={:?}, failures={:?}",
        r_p02_ok.verdict(),
        r_p02_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // ------------------------------------------------------------------------
    // P0-3: Protocol loop MUST havoc/induct ordinary mutated local state (`token = 1` vs `token = 0`)!
    // ------------------------------------------------------------------------
    let p0_3_proto = r#"
#protocol OnlyZero() {
    var calls = 0
    after[phase=all] emit(x) -> ok {
        assert x == 0
        calls = calls + 1
    }
    ensures calls >= 0
}
#spec send_tokens {
    ensures emit satisfies OnlyZero()
}
"#;
    for (label, init_val, body_val, expect_proved) in [
        ("zero_stays_zero", 0, 0, true),
        ("one_stays_one", 1, 1, false),
        ("zero_mutates_to_one", 0, 1, false),
    ] {
        let src = format!(
            r#"
pub fn send_tokens<@w>(limit: i64, emit: (dyn Fn^(i64) -> bool)@w) -> bool {{
    var i: i64 = 0
    var token: i64 = {init_val}
    while i < limit {{
        let _ = emit(token)
        token = {body_val}
        i += 1
    }}
    return true
}}
"#
        );
        let rep = prove_source(
            &format!("r4_p03_{label}"),
            &src,
            Some(p0_3_proto),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R4 P0-3 `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R4 P0-3 `{label}` expected proved={expect_proved}, got verdict={:?}",
            rep.verdict()
        );
    }

    // ------------------------------------------------------------------------
    // P0-4: Model functions MUST NOT drop unrecognized `.filter(...)` OR predicate extra args!
    // ------------------------------------------------------------------------
    for (label, model_body) in [
        ("filter_false", "rs.filter(r => false).map(r => r.seq_no)"),
        (
            "filter_gt_zero",
            "rs.filter(r => r.seq_no > 0).map(r => r.seq_no)",
        ),
    ] {
        let mut_zilp = PAGED_STREAM_ZILP.replacen("rs.map(r => r.seq_no)", model_body, 1);
        assert_ne!(mut_zilp, PAGED_STREAM_ZILP);
        let rep = prove_source(
            &format!("r4_p04_{label}"),
            PAGED_STREAM_ZIL,
            Some(&mut_zilp),
            &z3_opts,
        );
        assert!(
            rep.proved.is_some() && !rep.is_proved(),
            "R4 P0-4 `{label}` MUST be REJECTED (unrecognized filter must never degrade to map)! verdict={:?}",
            rep.verdict()
        );
    }

    let p0_4_extra_arg_src = r#"
pub struct Row {
    pub seq_no: i64,
}
pub struct @Table {
    pub rows: Vec<Row>,
}
fn pick_row(r: Row^, tag: i64) -> bool with sync {
    return r.seq_no == tag
}
pub fn stream_filtered<@a, @w>(
    tbl: Table@a,
    emit_page: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w,
) -> bool {
    let total = tbl.rows.len()
    if total == 0 {
        var empty: Vec<i64> = Vec.new()
        if !emit_page(1u64, empty, true) {
            return false
        }
        return true
    }
    var pos = 0
    while pos < total {
        let limit = if pos + 4 < total { pos + 4 } else { total }
        var page: Vec<i64> = Vec.new()
        var j = pos
        while j < limit {
            let rec = tbl.rows.at(j)
            if pick_row(rec, 1) {
                page.push(rec.seq_no)
            }
            j += 1
        }
        let is_eof = limit == total
        if !emit_page(1u64, page, is_eof) {
            return false
        }
        pos = limit
    }
    return true
}
"#;
    let mk_p04_zilp = |model_arg: i64| {
        format!(
            r#"
#model fn wanted_rows(rs: Seq<Row>) -> Seq<i64> {{
    rs.filter(r => pick_row(r, {model_arg})).map(r => r.seq_no)
}}
#protocol FilteredPages(sid: u64, expected: Seq<i64>, ok_done: bool, aborted: bool) {{
    var received = Seq.empty()
    var closed = false
    var failed = false
    after[phase=all] emit_page(s, pg, eof) -> accepted {{
        assert s == sid
        assert !closed && !failed
        if accepted {{
            received = received ++ pg
            assert received.is_prefix_of(expected)
            if eof {{
                assert received == expected
                closed = true
            }}
        }} else {{
            failed = true
        }}
    }}
    ensures received.is_prefix_of(expected)
    ensures ok_done == closed
    ensures ok_done ==> received == expected
    ensures !ok_done ==> aborted
}}
#spec stream_filtered {{
    let want = old(wanted_rows(tbl.rows.seq()))
    ensures emit_page satisfies FilteredPages(
        sid: 1,
        expected: want,
        ok_done: result,
        aborted: rejected
    )
}}
"#
        )
    };
    let r_p04_mismatch = prove_source(
        "r4_p04_extra_arg_mismatch",
        p0_4_extra_arg_src,
        Some(&mk_p04_zilp(2)),
        &strict_opts,
    );
    assert!(
        r_p04_mismatch.proved.is_some() && !r_p04_mismatch.is_proved(),
        "R4 P0-4: `pick_row(rec, 1)` vs model `pick_row(r, 2)` MUST be REJECTED! verdict={:?}, diags={:?}",
        r_p04_mismatch.verdict(),
        r_p04_mismatch.diagnostics
    );
    let r_p04_match = prove_source(
        "r4_p04_extra_arg_match",
        p0_4_extra_arg_src,
        Some(&mk_p04_zilp(1)),
        &strict_opts,
    );
    assert!(
        r_p04_match.is_proved(),
        "R4 P0-4: `pick_row(rec, 1)` vs model `pick_row(r, 1)` MUST PROVE under --strict! verdict={:?}, failures={:?}",
        r_p04_match.verdict(),
        r_p04_match
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // ------------------------------------------------------------------------
    // P0-5: `ensures_cancel contribution(stats.stops) == 1` MUST track exact arithmetic delta
    // (0, +1, +1;+1, +0, +2)!
    // ------------------------------------------------------------------------
    let p0_5_zilp = r#"
#protocol StopProto() {
    var pings = 0
    after[phase=all] ping() -> ok {
        pings = pings + 1
    }
    ensures pings >= 0
}
#spec cancellable_worker {
    ensures ping satisfies StopProto()
    ensures_cancel contribution(stats.stops) == 1
}
"#;
    for (label, defer_body, expect_proved) in [
        ("no_write", "", false),
        ("plus_1", "stats.stops += 1", true),
        (
            "plus_1_twice",
            "stats.stops += 1\n        stats.stops += 1",
            false,
        ),
        ("plus_0", "stats.stops += 0", false),
        ("plus_2", "stats.stops += 2", false),
    ] {
        let src = format!(
            r#"
pub struct @StopStats {{
    pub stops: i64,
}}
pub fn cancellable_worker<@w>(stats: StopStats@w, ping: (dyn Fn^() -> bool)@w) -> bool {{
    defer {{
        {defer_body}
    }}
    let _ = ping()
    yield_now()
    return true
}}
"#
        );
        let rep = prove_source(
            &format!("r4_p05_{label}"),
            &src,
            Some(p0_5_zilp),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R4 P0-5 `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R4 P0-5 `{label}` expected proved={expect_proved}, got verdict={:?}",
            rep.verdict()
        );
    }

    // ------------------------------------------------------------------------
    // P0-6: `after[phase=all|body|cleanup]` MUST bind to actual execution phase,
    // AND nonexistent protocol target `no_such_callback` MUST be REJECTED!
    // ------------------------------------------------------------------------
    let p0_6_src = r#"
pub fn emit_once<@w>(emit: (dyn Fn^() -> bool)@w) -> bool {
    let _ = emit()
    return true
}
"#;
    for (label, phase, expected_count, expect_proved) in [
        ("all_1", "all", 1, true),
        ("body_1", "body", 1, true),
        ("cleanup_1", "cleanup", 1, false),
        ("cleanup_0", "cleanup", 0, true),
    ] {
        let zilp = format!(
            r#"
#protocol PhaseProto() {{
    var calls = 0
    after[phase={phase}] emit() -> ok {{
        calls = calls + 1
    }}
    ensures calls == {expected_count}
}}
#spec emit_once {{
    ensures emit satisfies PhaseProto()
}}
"#
        );
        let rep = prove_source(
            &format!("r4_p06_{label}"),
            p0_6_src,
            Some(&zilp),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R4 P0-6 `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R4 P0-6 `{label}` expected proved={expect_proved}, got verdict={:?}",
            rep.verdict()
        );
    }

    let p0_6_bad_target_src = r#"
pub fn dispatch_bad<@w>(
    send_req: (dyn Fn^(i64) -> bool)@w,
    recv_resp: (dyn Fn^(i64) -> bool)@w,
) -> bool {
    if !send_req(1) {
        return false
    }
    if !recv_resp(1) {
        return false
    }
    return true
}
"#;
    let p0_6_bad_target_zilp = r#"
#protocol ReqResp(max_in_flight: i64) {
    var pending = 0
    after[phase=all] send_req(id) -> ok {
        assert pending < max_in_flight
        if ok {
            pending = pending + 1
        }
    }
    after[phase=all] recv_resp(id) -> ok {
        assert pending >= 1
        if ok {
            pending = pending - 1
        }
    }
    ensures pending == 0
}
#spec dispatch_bad {
    ensures no_such_callback satisfies ReqResp(max_in_flight: 1)
}
"#;
    let r_p06_bad = prove_source(
        "r4_p06_nonexistent_target",
        p0_6_bad_target_src,
        Some(p0_6_bad_target_zilp),
        &strict_opts,
    );
    assert!(
        r_p06_bad.proved.is_some() && !r_p06_bad.is_proved(),
        "R4 P0-6: nonexistent protocol target `no_such_callback` MUST be REJECTED! verdict={:?}",
        r_p06_bad.verdict()
    );

    // ------------------------------------------------------------------------
    // P0-7: Free `#spec score` MUST NOT pollute `Second.score`'s inline `#assert`,
    // AND inline `#assert` inside `if x == 0 { #assert x == 0 }` MUST receive path condition!
    // ------------------------------------------------------------------------
    let p0_7_pollute_src = r#"
pub fn score(x: i64) -> i64 {
    return x
}
pub struct Second {
    pub v: i64,
}
impl Second {
    pub fn score(self^, x: i64) -> i64 {
        #assert x == 0
        return self.v
    }
}
"#;
    let p0_7_free_spec = r#"
#spec score {
    requires x == 0
    ensures result == 0
}
"#;
    let r_p07_pollute = prove_source(
        "r4_p07_no_cross_fn_pollution",
        p0_7_pollute_src,
        Some(p0_7_free_spec),
        &strict_opts,
    );
    assert!(
        r_p07_pollute.proved.is_some() && !r_p07_pollute.is_proved(),
        "R4 P0-7: free `#spec score` MUST NOT pollute `Second.score` `#assert x == 0`! verdict={:?}",
        r_p07_pollute.verdict()
    );
    let p0_7_method_spec = r#"
#spec Second.score {
    requires x == 0
}
"#;
    let r_p07_qualified = prove_source(
        "r4_p07_qualified_method_spec",
        p0_7_pollute_src,
        Some(p0_7_method_spec),
        &strict_opts,
    );
    assert!(
        r_p07_qualified.is_proved(),
        "R4 P0-7: qualified `#spec Second.score` MUST prove `Second.score` `#assert x == 0`! verdict={:?}, failures={:?}",
        r_p07_qualified.verdict(),
        r_p07_qualified
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let p0_7_path_ok_src = r#"
pub fn branch_assert_ok(x: i64) -> i64 {
    if x == 0 {
        #assert x == 0
        return 0
    }
    return 1
}
"#;
    let r_p07_path_ok = prove_source("r4_p07_path_cond_ok", p0_7_path_ok_src, None, &strict_opts);
    assert!(
        r_p07_path_ok.is_proved(),
        "R4 P0-7: `if x == 0 {{ #assert x == 0 }}` MUST PROVE under --strict! verdict={:?}, failures={:?}",
        r_p07_path_ok.verdict(),
        r_p07_path_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let p0_7_path_bad_src = r#"
pub fn branch_assert_bad(x: i64) -> i64 {
    if x == 0 {
        #assert x == 1
        return 0
    }
    return 1
}
"#;
    let r_p07_path_bad = prove_source(
        "r4_p07_path_cond_bad",
        p0_7_path_bad_src,
        None,
        &strict_opts,
    );
    assert!(
        r_p07_path_bad.proved.is_some() && !r_p07_path_bad.is_proved(),
        "R4 P0-7: `if x == 0 {{ #assert x == 1 }}` MUST be REJECTED! verdict={:?}",
        r_p07_path_bad.verdict()
    );

    // ------------------------------------------------------------------------
    // P1-1: Mixed ordinary `ensures` + `#protocol` `satisfies` in one `#spec` MUST compose
    // (NOT return `Incomplete`)!
    // ------------------------------------------------------------------------
    let p1_1_ok_zilp = r#"
#protocol ReqRespMixed(max_in_flight: i64) {
    var pending = 0
    after[phase=all] send_req(id) -> ok {
        assert pending < max_in_flight
        if ok {
            pending = pending + 1
        }
    }
    after[phase=all] recv_resp(id) -> ok {
        assert pending >= 1
        pending = pending - 1
    }
    ensures pending == 0
}
#spec dispatch_bad {
    ensures send_req satisfies ReqRespMixed(max_in_flight: 1)
    ensures true
}
"#;
    let r_p11_ok = prove_source(
        "r4_p11_mixed_ok",
        p0_6_bad_target_src,
        Some(p1_1_ok_zilp),
        &strict_opts,
    );
    assert!(
        r_p11_ok.is_proved(),
        "R4 P1-1: mixed `satisfies` + `ensures true` MUST PROVE under --strict! verdict={:?}, failures={:?}",
        r_p11_ok.verdict(),
        r_p11_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let p1_1_bad_zilp = p1_1_ok_zilp.replace("ensures true", "ensures false");
    let r_p11_bad = prove_source(
        "r4_p11_mixed_false",
        p0_6_bad_target_src,
        Some(&p1_1_bad_zilp),
        &strict_opts,
    );
    assert_eq!(
        r_p11_bad.verdict(),
        Some(ProveVerdict::Failed),
        "R4 P1-1: mixed `satisfies` + `ensures false` MUST be Failed (NOT Incomplete)! verdict={:?}",
        r_p11_bad.verdict()
    );

    // ------------------------------------------------------------------------
    // Heterogeneous 4th Protocol (`Balanced` credit/debit, ZERO Rust verifier changes!)
    // ------------------------------------------------------------------------
    let balanced_zilp = r#"
#protocol Balanced() {
    var balance = 0
    after[phase=all] credit(x) -> ok {
        balance = balance + x
    }
    after[phase=all] debit(y) -> ok {
        assert balance >= y
        balance = balance - y
    }
    ensures balance == 0
}
#spec settle {
    ensures credit satisfies Balanced()
}
"#;
    for (label, body, expect_proved) in [
        (
            "credit7_debit7",
            "let _ = credit(7)\n    let _ = debit(7)",
            true,
        ),
        (
            "credit7_debit6",
            "let _ = credit(7)\n    let _ = debit(6)",
            false,
        ),
        (
            "debit7_credit7",
            "let _ = debit(7)\n    let _ = credit(7)",
            false,
        ),
    ] {
        let src = format!(
            r#"
pub fn settle<@w>(
    credit: (dyn Fn^(i64) -> bool)@w,
    debit: (dyn Fn^(i64) -> bool)@w,
) -> bool {{
    {body}
    return true
}}
"#
        );
        let rep = prove_source(
            &format!("r4_balanced_{label}"),
            &src,
            Some(balanced_zilp),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R4 Balanced `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R4 Balanced `{label}` expected proved={expect_proved}, got verdict={:?}",
            rep.verdict()
        );
    }

    println!(
        "[R4-ADV] ALL GPT-6 Round-4 P0/P1 adversarial counterexamples (P0-1 quantifiers/fail-closed, P0-2 non-idempotent loop, P0-3 protocol loop local state, P0-4 filter+extra-arg models, P0-5 exact cancel delta, P0-6 phase+target binding, P0-7 cross-fn+path-cond inline asserts, P1-1 mixed contracts, Balanced protocol) VERIFIED/REJECTED!"
    );
}

#[test]
fn r5_unified_engine_cross_path_and_hoare_induction() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };

    let find_ob = |rep: &zil_driver::ProveReport, needle: &str| -> ObligationStatus {
        let p = rep
            .proved
            .as_ref()
            .expect("must pass Layer 1 before inspecting TrustLedger");
        p.trust_ledger
            .obligations
            .iter()
            .find(|o| o.name.contains(needle))
            .unwrap_or_else(|| {
                panic!(
                    "expected obligation matching `{needle}`, available: {:?}",
                    p.trust_ledger
                        .obligations
                        .iter()
                        .map(|o| (&o.name, o.status))
                        .collect::<Vec<_>>()
                )
            })
            .status
    };

    // ------------------------------------------------------------------------
    // Issue ① (R1 / R4): Shared entry `requires` consistency across ordinary `ensures`,
    // inline `#assert`, AND `#protocol satisfies` (`echo`)!
    // ------------------------------------------------------------------------
    let echo_src = r#"
pub fn echo<@w>(x: i64, emit: (dyn Fn^(i64) -> bool)@w) -> i64 {
    #assert x == 0
    let _ = emit(x)
    return x
}
"#;
    let echo_zilp_with_req = r#"
#protocol ZeroOnly() {
    after[phase=all] emit(v) -> ok {
        assert v == 0
    }
    ensures true
}
#spec echo {
    requires x == 0
    ensures result == 0
    ensures emit satisfies ZeroOnly()
}
"#;
    let r_echo_ok = prove_source(
        "r5_echo_ok",
        echo_src,
        Some(echo_zilp_with_req),
        &strict_opts,
    );
    assert!(
        r_echo_ok.proved.is_some() && r_echo_ok.is_proved(),
        "R5 ① echo with `requires x == 0` MUST PROVE all 3 paths under --strict! verdict={:?}, failures={:?}",
        r_echo_ok.verdict(),
        r_echo_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    assert_eq!(
        find_ob(&r_echo_ok, "stmt::echo::assert_0"),
        ObligationStatus::ProvedAlethe
    );
    assert_eq!(
        find_ob(&r_echo_ok, "spec_clause::echo::ensures_0"),
        ObligationStatus::ProvedAlethe
    );
    assert_eq!(
        find_ob(&r_echo_ok, "spec_clause::echo::satisfies_emit_ZeroOnly"),
        ObligationStatus::ProvedAlethe
    );

    let echo_zilp_no_req = echo_zilp_with_req.replace("requires x == 0\n", "");
    let r_echo_bad = prove_source(
        "r5_echo_no_req",
        echo_src,
        Some(&echo_zilp_no_req),
        &strict_opts,
    );
    assert!(r_echo_bad.proved.is_some() && r_echo_bad.verdict() == Some(ProveVerdict::Failed));
    assert_eq!(
        find_ob(&r_echo_bad, "stmt::echo::assert_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_echo_bad, "spec_clause::echo::ensures_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_echo_bad, "spec_clause::echo::satisfies_emit_ZeroOnly"),
        ObligationStatus::Failed
    );

    // ------------------------------------------------------------------------
    // Issue ② (R1 / R3 / R4): Mutated struct field consistency across ALL 3 paths (`mark`)!
    // ------------------------------------------------------------------------
    let mark_bad_src = r#"
pub struct Cell {
    pub value: i64,
}
pub fn mark<@w>(cell: Cell~, emit: (dyn Fn^(i64) -> bool)@w) -> i64 {
    cell.value = 1
    #assert cell.value == 0
    let _ = emit(cell.value)
    return cell.value
}
"#;
    let mark_bad_zilp = r#"
#protocol EmitZero() {
    after[phase=all] emit(v) -> ok {
        assert v == 0
    }
    ensures true
}
#spec mark {
    requires cell.value == 0
    ensures cell.value == 0
    ensures emit satisfies EmitZero()
}
"#;
    let r_mark_bad = prove_source(
        "r5_mark_bad",
        mark_bad_src,
        Some(mark_bad_zilp),
        &strict_opts,
    );
    assert!(
        r_mark_bad.proved.is_some() && r_mark_bad.verdict() == Some(ProveVerdict::Failed),
        "R5 ② mark asserting old value 0 after `cell.value = 1` MUST FAIL across all 3 paths! verdict={:?}",
        r_mark_bad.verdict()
    );
    assert_eq!(
        find_ob(&r_mark_bad, "stmt::mark::assert_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_mark_bad, "spec_clause::mark::ensures_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_mark_bad, "spec_clause::mark::satisfies_emit_EmitZero"),
        ObligationStatus::Failed
    );

    let mark_ok_src = r#"
pub struct Cell {
    pub value: i64,
}
pub fn mark<@w>(cell: Cell~, emit: (dyn Fn^(i64) -> bool)@w) -> i64 {
    cell.value = 1
    #assert cell.value == 1
    #assert old(cell.value) == 0
    let _ = emit(cell.value)
    return cell.value
}
"#;
    let mark_ok_zilp = r#"
#protocol EmitOne() {
    after[phase=all] emit(v) -> ok {
        assert v == 1
    }
    ensures true
}
#spec mark {
    requires cell.value == 0
    ensures cell.value == 1
    ensures emit satisfies EmitOne()
}
"#;
    let r_mark_ok = prove_source("r5_mark_ok", mark_ok_src, Some(mark_ok_zilp), &strict_opts);
    assert!(
        r_mark_ok.proved.is_some() && r_mark_ok.is_proved(),
        "R5 ② mark asserting updated value 1 & old value 0 MUST PROVE all paths! verdict={:?}, failures={:?}",
        r_mark_ok.verdict(),
        r_mark_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // ------------------------------------------------------------------------
    // Issue ③ (R2 / R4 / R5): Delayed loop mutation (`roll`) — falsified `#invariant`
    // MUST FAIL preservation AND MUST NEVER be assumed at loop exit!
    // ------------------------------------------------------------------------
    let roll_src = |next_pending: i64| {
        format!(
            r#"
pub struct Cell {{
    pub value: i64,
}}
pub fn roll(cell: Cell~, xs: Vec<i64>^) -> i64 {{
    var pending: i64 = 0
    cell.value = 0
    var i: i64 = 0
    while i < xs.len() {{
        #invariant cell.value == 0
        cell.value = pending
        pending = {next_pending}
        i += 1
    }}
    #assert cell.value == 0
    return cell.value
}}
"#
        )
    };
    let roll_zilp = r#"
#spec roll {
    ensures result == 0
}
"#;
    let r_roll_bad = prove_source("r5_roll_bad", &roll_src(1), Some(roll_zilp), &strict_opts);
    assert!(
        r_roll_bad.proved.is_some() && r_roll_bad.verdict() == Some(ProveVerdict::Failed),
        "R5 ③ roll with `pending = 1` MUST FAIL! verdict={:?}",
        r_roll_bad.verdict()
    );
    assert_eq!(
        find_ob(&r_roll_bad, "stmt::roll::invariant_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_roll_bad, "stmt::roll::assert_1"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_roll_bad, "spec_clause::roll::ensures_0"),
        ObligationStatus::Failed
    );

    let r_roll_ok = prove_source("r5_roll_ok", &roll_src(0), Some(roll_zilp), &strict_opts);
    assert!(
        r_roll_ok.proved.is_some() && r_roll_ok.is_proved(),
        "R5 ③ roll with `pending = 0` MUST PROVE invariant + post-assert + ensures! verdict={:?}, failures={:?}",
        r_roll_ok.verdict(),
        r_roll_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    assert_eq!(
        find_ob(&r_roll_ok, "stmt::roll::invariant_0"),
        ObligationStatus::ProvedAlethe
    );
    assert_eq!(
        find_ob(&r_roll_ok, "stmt::roll::assert_1"),
        ObligationStatus::ProvedAlethe
    );
    assert_eq!(
        find_ob(&r_roll_ok, "spec_clause::roll::ensures_0"),
        ObligationStatus::ProvedAlethe
    );

    // ------------------------------------------------------------------------
    // Issue ④ (R2 / R4): Mutated loop upper bound (`stop = 2`) MUST be havoced at loop head
    // across BOTH inline `#assert` AND `#protocol` observers!
    // ------------------------------------------------------------------------
    let stop_src = |next_stop: i64| {
        format!(
            r#"
pub fn bounded_mut<@w>(emit: (dyn Fn^(i64) -> bool)@w) -> i64 {{
    var i: i64 = 0
    var stop: i64 = 1
    while i < stop {{
        #assert i == 0
        let _ = emit(i)
        stop = {next_stop}
        i += 1
    }}
    return i
}}
"#
        )
    };
    let stop_zilp = r#"
#protocol OnlyZero() {
    after[phase=all] emit(v) -> ok {
        assert v == 0
    }
    ensures true
}
#spec bounded_mut {
    ensures emit satisfies OnlyZero()
}
"#;
    let r_stop_bad = prove_source("r5_stop_mut_2", &stop_src(2), Some(stop_zilp), &strict_opts);
    assert!(
        r_stop_bad.proved.is_some() && r_stop_bad.verdict() == Some(ProveVerdict::Failed),
        "R5 ④ mutated bound `stop = 2` MUST FAIL both `#assert i == 0` and protocol `assert v == 0`! verdict={:?}",
        r_stop_bad.verdict()
    );
    assert_eq!(
        find_ob(&r_stop_bad, "stmt::bounded_mut::assert_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(
            &r_stop_bad,
            "spec_clause::bounded_mut::satisfies_emit_OnlyZero"
        ),
        ObligationStatus::Failed
    );

    let r_stop_ok = prove_source(
        "r5_stop_const_1",
        &stop_src(1),
        Some(stop_zilp),
        &strict_opts,
    );
    assert!(
        r_stop_ok.proved.is_some() && r_stop_ok.is_proved(),
        "R5 ④ constant bound `stop = 1` MUST PROVE both `#assert i == 0` and protocol `assert v == 0`! verdict={:?}, failures={:?}",
        r_stop_ok.verdict(),
        r_stop_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // ------------------------------------------------------------------------
    // Issue ⑤ (R7): Independent per-place `contribution(obj.field)` deltas — order-invariant!
    // ------------------------------------------------------------------------
    let contrib_src = r#"
pub struct @Stats {
    pub stops: i64,
    pub total: i64,
}
pub fn cancel_two<@w>(stats: Stats@w) -> bool {
    defer {
        stats.stops += 1
    }
    yield_now()
    return true
}
"#;
    for (label, clause, expect_proved) in [
        (
            "bad_stops_first",
            "ensures_cancel contribution(stats.stops) == 1 && contribution(stats.total) == 1",
            false,
        ),
        (
            "bad_total_first",
            "ensures_cancel contribution(stats.total) == 1 && contribution(stats.stops) == 1",
            false,
        ),
        (
            "ok_stops_first",
            "ensures_cancel contribution(stats.stops) == 1 && contribution(stats.total) == 0",
            true,
        ),
        (
            "ok_total_first",
            "ensures_cancel contribution(stats.total) == 0 && contribution(stats.stops) == 1",
            true,
        ),
    ] {
        let zilp = format!("#spec cancel_two {{\n    {clause}\n}}\n");
        let rep = prove_source(
            &format!("r5_contrib_{label}"),
            contrib_src,
            Some(&zilp),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R5 ⑤ `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R5 ⑤ `{label}` expected proved={expect_proved}, got verdict={:?}, failures={:?}",
            rep.verdict(),
            rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
        );
    }

    // ------------------------------------------------------------------------
    // Issue ⑥ (R6): Machine-integer quantifier bounds (`u8`) enforced identically across
    // ALL THREE paths (ordinary `ensures`, inline `#assert`, AND `#protocol ensures`)!
    // ------------------------------------------------------------------------
    let quant_cases = [
        ("exists_u8_7", "exists x: u8, x == 7", true),
        ("exists_u8_neg", "exists x: u8, x < 0", false),
        ("exists_u8_256", "exists x: u8, x == 256", false),
        ("forall_u8_ge0", "forall x: u8, x >= 0", true),
    ];
    for (qlabel, qexpr, expect_proved) in quant_cases {
        // Path A: ordinary `#spec ensures`
        let src_spec = "pub fn qfn() -> i64 { return 0 }\n";
        let zilp_spec = format!("#spec qfn {{ ensures {qexpr} }}\n");
        let rep_spec = prove_source(
            &format!("r5_q_spec_{qlabel}"),
            src_spec,
            Some(&zilp_spec),
            &z3_opts,
        );
        assert!(rep_spec.proved.is_some());
        assert_eq!(
            rep_spec.is_proved(),
            expect_proved,
            "R5 ⑥ ordinary `#spec` `{qlabel}` expected proved={expect_proved}, got {:?}",
            rep_spec.verdict()
        );

        // Path B: inline `#assert`
        let src_inline = format!("pub fn qfn() -> i64 {{\n    #assert {qexpr}\n    return 0\n}}\n");
        let rep_inline = prove_source(
            &format!("r5_q_inline_{qlabel}"),
            &src_inline,
            None,
            &z3_opts,
        );
        assert!(rep_inline.proved.is_some());
        assert_eq!(
            rep_inline.is_proved(),
            expect_proved,
            "R5 ⑥ inline `#assert` `{qlabel}` expected proved={expect_proved}, got {:?}",
            rep_inline.verdict()
        );

        // Path C: `#protocol ensures`
        let src_proto = r#"
pub fn qping<@w>(ping: (dyn Fn^() -> bool)@w) -> bool {
    let _ = ping()
    return true
}
"#;
        let zilp_proto = format!(
            r#"
#protocol QProto() {{
    var calls = 0
    after[phase=all] ping() -> ok {{
        calls = calls + 1
    }}
    ensures {qexpr}
}}
#spec qping {{
    ensures ping satisfies QProto()
}}
"#
        );
        let rep_proto = prove_source(
            &format!("r5_q_proto_{qlabel}"),
            src_proto,
            Some(&zilp_proto),
            &z3_opts,
        );
        assert!(rep_proto.proved.is_some());
        assert_eq!(
            rep_proto.is_proved(),
            expect_proved,
            "R5 ⑥ `#protocol` `{qlabel}` expected proved={expect_proved}, got {:?}",
            rep_proto.verdict()
        );
    }

    // ------------------------------------------------------------------------
    // Issue ⑦ (R8): Normal-return `defer { emit(7) }` classified as `NormalCleanup` (`cleanup`),
    // NOT `body`, while still observed by `phase=all`!
    // ------------------------------------------------------------------------
    let finish_src = r#"
pub trait SyncEmit {
    fn call(self: Self^, x: i64) -> bool with sync;
}
pub fn finish<@w>(emit: (dyn SyncEmit)@w) -> bool {
    defer {
        let _ = emit.call(7)
    }
    return true
}
"#;
    for (label, phase_str, expected_calls, expect_proved) in [
        ("all_eq_1", "all", 1, true),
        ("cleanup_eq_1", "cleanup", 1, true),
        ("cleanup_eq_0_bad", "cleanup", 0, false),
        ("body_eq_0", "body", 0, true),
        ("body_eq_1_bad", "body", 1, false),
    ] {
        let zilp = format!(
            r#"
#protocol FinishPhase() {{
    var calls = 0
    after[phase={phase_str}] emit(x) -> ok {{
        calls = calls + 1
    }}
    ensures calls == {expected_calls}
}}
#spec finish {{
    ensures emit satisfies FinishPhase()
}}
"#
        );
        let rep = prove_source(
            &format!("r5_defer_{label}"),
            finish_src,
            Some(&zilp),
            &strict_opts,
        );
        assert!(
            rep.proved.is_some(),
            "R5 ⑦ `{label}` must pass Layer 1; diags={:?}",
            rep.diagnostics
        );
        assert_eq!(
            rep.is_proved(),
            expect_proved,
            "R5 ⑦ `{label}` expected proved={expect_proved}, got verdict={:?}, failures={:?}",
            rep.verdict(),
            rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
        );
    }

    // ------------------------------------------------------------------------
    // Issue ⑧: Non-callable protocol target (`amount: i64`) AND arity mismatch MUST be REJECTED!
    // ------------------------------------------------------------------------
    let quote_src = "pub fn quote(amount: i64) -> i64 { return amount }\n";
    let quote_zilp = r#"
#protocol Never() {
    after[phase=all] amount(x) -> ok {
        assert false
    }
    ensures true
}
#spec quote {
    ensures amount satisfies Never()
}
"#;
    let r_quote = prove_source("r5_non_callable", quote_src, Some(quote_zilp), &strict_opts);
    assert!(
        r_quote.proved.is_some() && r_quote.verdict() == Some(ProveVerdict::Failed),
        "R5 ⑧ non-callable `amount satisfies Never()` MUST be Failed! verdict={:?}",
        r_quote.verdict()
    );

    let arity_src = r#"
pub fn bad_arity<@w>(emit: (dyn Fn^(i64) -> bool)@w) -> bool {
    let _ = emit(1)
    return true
}
"#;
    let arity_zilp = r#"
#protocol TwoArgs() {
    after[phase=all] emit(a, b) -> ok {
        assert a == b
    }
    ensures true
}
#spec bad_arity {
    ensures emit satisfies TwoArgs()
}
"#;
    let r_arity = prove_source(
        "r5_arity_mismatch",
        arity_src,
        Some(arity_zilp),
        &strict_opts,
    );
    assert!(
        r_arity.proved.is_some() && r_arity.verdict() == Some(ProveVerdict::Failed),
        "R5 ⑧ callback arity mismatch MUST be Failed! verdict={:?}",
        r_arity.verdict()
    );

    // ------------------------------------------------------------------------
    // Issue ⑨: Semantic model equivalence (inlined pure predicate fn & `filter(r => true)` == `map`)!
    // ------------------------------------------------------------------------
    let sem_map_src = r#"
pub struct Row {
    pub seq_no: i64,
    pub payload: i64,
}
pub struct @Table {
    pub rows: Vec<Row>,
}
pub fn pick_row(r: Row^, target: i64) -> bool {
    return r.seq_no == target
}
pub fn stream_unfiltered<@a, @w>(
    tbl: Table@a,
    emit_page: (dyn Fn^(Vec<i64>, bool) -> bool)@w,
) -> bool {
    let total = tbl.rows.len()
    if total == 0 {
        let empty: Vec<i64> = Vec.new()
        return emit_page(empty, true)
    }
    var pos: i64 = 0
    while pos < total {
        let limit = if pos + 4 < total { pos + 4 } else { total }
        var page: Vec<i64> = Vec.new()
        var j = pos
        while j < limit {
            let rec = tbl.rows.at(j)
            page.push(rec.seq_no)
            j += 1
        }
        let is_eof = limit == total
        if !emit_page(page, is_eof) {
            return false
        }
        pos = limit
    }
    return true
}
pub fn stream_filtered_fn<@a, @w>(
    tbl: Table@a,
    emit_page: (dyn Fn^(Vec<i64>, bool) -> bool)@w,
) -> bool {
    let total = tbl.rows.len()
    if total == 0 {
        let empty: Vec<i64> = Vec.new()
        return emit_page(empty, true)
    }
    var pos: i64 = 0
    while pos < total {
        let limit = if pos + 4 < total { pos + 4 } else { total }
        var page: Vec<i64> = Vec.new()
        var j = pos
        while j < limit {
            let rec = tbl.rows.at(j)
            if pick_row(rec, 1) {
                page.push(rec.seq_no)
            }
            j += 1
        }
        let is_eof = limit == total
        if !emit_page(page, is_eof) {
            return false
        }
        pos = limit
    }
    return true
}
"#;
    let sem_true_filter_zilp = r#"
#model fn all_true(rs: Seq<Row>) -> Seq<i64> {
    rs.filter(r => true).map(r => r.seq_no)
}
#protocol SemStream(expected: Seq<i64>, ok_done: bool) {
    var received = empty()
    var closed = false
    var failed = false
    after[phase=all] emit_page(pg, eof) -> accepted {
        assert !closed
        if accepted {
            received = received ++ pg
            assert received.is_prefix_of(expected)
            if eof {
                assert received == expected
                closed = true
            }
        } else {
            failed = true
        }
    }
    ensures ok_done ==> (closed && received == expected)
    ensures !ok_done ==> (received.is_prefix_of(expected) && failed)
}
#spec stream_unfiltered {
    stable tbl.rows
    let expected = old(all_true(tbl.rows^))
    ensures emit_page satisfies SemStream(expected: expected, ok_done: result)
}
"#;
    let r_sem_true = prove_source(
        "r5_sem_filter_true_equiv",
        sem_map_src,
        Some(sem_true_filter_zilp),
        &strict_opts,
    );
    assert!(
        r_sem_true.proved.is_some() && r_sem_true.is_proved(),
        "R5 ⑨ `filter(r => true).map(r => r.seq_no)` MUST be semantically equivalent to unfiltered `map`! verdict={:?}, failures={:?}",
        r_sem_true.verdict(),
        r_sem_true.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let sem_inline_pred_zilp = sem_true_filter_zilp
        .replace(
            "rs.filter(r => true).map(r => r.seq_no)",
            "rs.filter(r => r.seq_no == 1).map(r => r.seq_no)",
        )
        .replace("#spec stream_unfiltered", "#spec stream_filtered_fn");
    let r_sem_inline = prove_source(
        "r5_sem_inlined_pred_equiv",
        sem_map_src,
        Some(&sem_inline_pred_zilp),
        &strict_opts,
    );
    assert!(
        r_sem_inline.proved.is_some() && r_sem_inline.is_proved(),
        "R5 ⑨ `pick_row(rec, 1)` MUST be semantically equivalent to `r.seq_no == 1`! verdict={:?}, failures={:?}",
        r_sem_inline.verdict(),
        r_sem_inline
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let sem_inline_pred_bad_zilp = sem_inline_pred_zilp.replace("r.seq_no == 1", "r.seq_no == 2");
    let r_sem_inline_bad = prove_source(
        "r5_sem_inlined_pred_mismatch",
        sem_map_src,
        Some(&sem_inline_pred_bad_zilp),
        &strict_opts,
    );
    assert!(
        r_sem_inline_bad.proved.is_some()
            && r_sem_inline_bad.verdict() == Some(ProveVerdict::Failed),
        "R5 ⑨ `pick_row(rec, 1)` vs `r.seq_no == 2` MUST be REJECTED! verdict={:?}",
        r_sem_inline_bad.verdict()
    );

    // ------------------------------------------------------------------------
    // Issue ⑩: Type-qualified cross-function domain stability alias (`cat` vs `catalog`)!
    // ------------------------------------------------------------------------
    let alias_stab_src = r#"
pub struct @Catalog {
    pub items: Vec<i64>,
}
pub fn mutate_catalog<@a>(cat: Catalog@a) {
    cat.items.push(99)
}
pub fn scan_catalog<@a, @w>(
    catalog: Catalog@a,
    emit: (dyn Fn^(i64) -> bool)@w,
) -> bool {
    let n = catalog.items.len()
    yield_now()
    let _ = emit(n)
    return true
}
"#;
    let alias_stab_no_stable = r#"
#protocol OneEmit() {
    var calls = 0
    after[phase=all] emit(n) -> ok {
        calls = calls + 1
    }
    ensures calls == 1
}
#spec scan_catalog {
    ensures emit satisfies OneEmit()
}
"#;
    let r_alias_bad = prove_source(
        "r5_domain_alias_missing_stable",
        alias_stab_src,
        Some(alias_stab_no_stable),
        &strict_opts,
    );
    assert!(
        r_alias_bad.proved.is_some() && r_alias_bad.verdict() == Some(ProveVerdict::Failed),
        "R5 ⑩ cross-fn write to `cat.items` (same ADT `Catalog`) MUST fail stability on `catalog.items` without `stable`! verdict={:?}",
        r_alias_bad.verdict()
    );

    let alias_stab_with_stable = alias_stab_no_stable.replace(
        "#spec scan_catalog {\n",
        "#spec scan_catalog {\n    stable catalog.items\n",
    );
    let r_alias_ok = prove_source(
        "r5_domain_alias_with_stable",
        alias_stab_src,
        Some(&alias_stab_with_stable),
        &strict_opts,
    );
    assert!(
        r_alias_ok.proved.is_some() && r_alias_ok.is_proved(),
        "R5 ⑩ `stable catalog.items` MUST discharge cross-fn alias stability under --strict! verdict={:?}, failures={:?}",
        r_alias_ok.verdict(),
        r_alias_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // ------------------------------------------------------------------------
    // Bonus R5 Soundness Checks:
    // (a) Conditional constant loop field write (`if cond { self.flag = false }`) MUST FAIL!
    // (b) Contradictory `requires x > 0 && x < 0` MUST FAIL across all 3 paths (anti-vacuity)!
    // ------------------------------------------------------------------------
    let cond_flag_src = r#"
pub struct Toggle {
    pub flag: bool,
}
impl Toggle {
    pub fn maybe_clear(self~, xs: Vec<i64>^, cond: bool) {
        var i: i64 = 0
        while i < xs.len() {
            if cond {
                self.flag = false
            }
            i += 1
        }
    }
}
"#;
    let cond_flag_zilp = r#"
#spec Toggle.maybe_clear {
    ensures old(xs.seq()).len() > 0 ==> self.flag == false
}
"#;
    let r_cond_flag = prove_source(
        "r5_bonus_cond_flag_bad",
        cond_flag_src,
        Some(cond_flag_zilp),
        &strict_opts,
    );
    assert!(
        r_cond_flag.proved.is_some() && r_cond_flag.verdict() == Some(ProveVerdict::Failed),
        "R5 bonus: conditional `if cond {{ self.flag = false }}` MUST NOT prove `self.flag == false`! verdict={:?}",
        r_cond_flag.verdict()
    );

    let vacuous_req_zilp = echo_zilp_with_req.replace("requires x == 0", "requires x > 0 && x < 0");
    let r_vac = prove_source(
        "r5_bonus_vacuous_req",
        echo_src,
        Some(&vacuous_req_zilp),
        &strict_opts,
    );
    assert!(
        r_vac.proved.is_some() && r_vac.verdict() == Some(ProveVerdict::Failed),
        "R5 bonus: vacuous `requires x > 0 && x < 0` MUST FAIL across all 3 paths! verdict={:?}",
        r_vac.verdict()
    );
    assert_eq!(
        find_ob(&r_vac, "stmt::echo::assert_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_vac, "spec_clause::echo::ensures_0"),
        ObligationStatus::Failed
    );
    assert_eq!(
        find_ob(&r_vac, "spec_clause::echo::satisfies_emit_ZeroOnly"),
        ObligationStatus::Failed
    );

    println!(
        "[R5-UNIFIED] ALL 10 GPT-6 Round-5 R1-R10 scenarios + bonus conditional-loop & vacuous-requires gates VERIFIED/REJECTED!"
    );
}

#[test]
fn r6_gpt6_soundness_and_typed_logic_ir() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };

    let find_ob = |rep: &zil_driver::ProveReport, key: &str| -> ObligationStatus {
        rep.proved
            .as_ref()
            .expect("must pass Layer 1")
            .trust_ledger
            .obligations
            .iter()
            .find(|o| o.name == key)
            .unwrap_or_else(|| {
                panic!(
                    "expected obligation `{key}`, got {:?}",
                    rep.proved
                        .as_ref()
                        .unwrap()
                        .trust_ledger
                        .obligations
                        .iter()
                        .map(|o| (&o.name, o.status))
                        .collect::<Vec<_>>()
                )
            })
            .status
    };

    // =========================================================================
    // P0-1 + Rule 1: ZERO unverified auto-derived loop invariants!
    // GPT-6's exact cursor-resetting counterexample (`var i = 1; while i < stop { ...; i = 0 }`)
    // MUST FAIL on ALL THREE paths (#assert, #protocol, ensures) — both combined AND isolated!
    // =========================================================================
    let p0_1_combined_src = r#"
pub fn reset_loop<@w>(emit: (dyn Fn^(i64) -> bool)@w) -> i64 {
    var i: i64 = 1
    let stop: i64 = 2
    while i < stop {
        #assert i == 1
        let _ = emit(i)
        if i == 0 {
            return 0
        }
        i = 0
    }
    return 7
}
pub fn main() -> i64 { return 0 }
"#;
    let p0_1_combined_zilp = r#"
#protocol OnlyOne() {
    after[phase=all] emit(v) -> ok {
        assert v == 1
    }
    ensures true
}
#spec reset_loop {
    ensures emit satisfies OnlyOne()
    ensures result == 7
}
"#;
    for (tag, opts) in [("z3", &z3_opts), ("strict_cvc5", &strict_opts)] {
        let rep = prove_source(
            &format!("r6_p01_combined_{tag}"),
            p0_1_combined_src,
            Some(p0_1_combined_zilp),
            opts,
        );
        assert_eq!(
            rep.verdict(),
            Some(ProveVerdict::Failed),
            "R6 P0-1 ({tag}): cursor-resetting loop MUST FAIL! report={:?}",
            rep.verdict()
        );
        assert_eq!(
            find_ob(&rep, "stmt::reset_loop::assert_0"),
            ObligationStatus::Failed,
            "R6 P0-1 ({tag}): `#assert i == 1` MUST FAIL!"
        );
        assert_eq!(
            find_ob(&rep, "spec_clause::reset_loop::satisfies_emit_OnlyOne"),
            ObligationStatus::Failed,
            "R6 P0-1 ({tag}): `#protocol OnlyOne` `assert v == 1` MUST FAIL!"
        );
        assert_eq!(
            find_ob(&rep, "spec_clause::reset_loop::ensures_0"),
            ObligationStatus::Failed,
            "R6 P0-1 ({tag}): `ensures result == 7` MUST FAIL!"
        );
    }

    // Isolated checks: each of the three obligations alone MUST fail!
    let p0_1_assert_only = r#"
pub fn reset_assert() -> i64 {
    var i: i64 = 1
    let stop: i64 = 2
    while i < stop {
        #assert i == 1
        i = 0
    }
    return 7
}
pub fn main() -> i64 { return 0 }
"#;
    assert_eq!(
        prove_source("r6_p01_assert_only", p0_1_assert_only, None, &strict_opts).verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-1 isolated `#assert i == 1` MUST FAIL!"
    );

    let p0_1_ensures_only = r#"
pub fn reset_ensures() -> i64 {
    var i: i64 = 1
    let stop: i64 = 2
    while i < stop {
        if i == 0 {
            return 0
        }
        i = 0
    }
    return 7
}
pub fn main() -> i64 { return 0 }
"#;
    assert_eq!(
        prove_source(
            "r6_p01_ensures_only",
            p0_1_ensures_only,
            Some("#spec reset_ensures { ensures result == 7 }"),
            &strict_opts,
        )
        .verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-1 isolated `ensures result == 7` MUST FAIL!"
    );

    // Valid cursor-resetting loop: rollback + retraction of `cursor_lb` MUST still PROVE!
    let p0_1_valid_reset = r#"
pub fn reset_valid() -> i64 {
    var i: i64 = 1
    let stop: i64 = 2
    while i < stop {
        #assert i < 2
        if i == 0 {
            return 0
        }
        i = 0
    }
    return 7
}
pub fn main() -> i64 { return 0 }
"#;
    let r_valid_reset = prove_source(
        "r6_p01_valid_reset",
        p0_1_valid_reset,
        Some("#spec reset_valid { ensures result == 0 || result == 7 }"),
        &strict_opts,
    );
    assert_eq!(
        r_valid_reset.verdict(),
        Some(ProveVerdict::Proved),
        "R6 P0-1 valid cursor-resetting loop MUST PROVE after retracting cursor_lb! failures={:?}",
        r_valid_reset
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // Monotonic loop: `cursor_lb` MUST actually be verified and logged in `TrustLedger`!
    let p0_1_mono_src = r#"
pub fn mono_loop() -> i64 {
    var i: i64 = 1
    let stop: i64 = 5
    while i < stop {
        #assert i >= 1
        i += 1
    }
    return i
}
pub fn main() -> i64 { return 0 }
"#;
    let r_mono = prove_source(
        "r6_p01_mono_logged",
        p0_1_mono_src,
        Some("#spec mono_loop { ensures result >= 1 }"),
        &strict_opts,
    );
    assert_eq!(
        r_mono.verdict(),
        Some(ProveVerdict::Proved),
        "R6 P0-1 monotonic loop MUST PROVE under --strict! failures={:?}",
        r_mono.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let mono_ledger = &r_mono.proved.as_ref().unwrap().trust_ledger;
    assert!(
        mono_ledger.obligations.iter().any(|o| {
            o.name.contains("loop_auto_inv::mono_loop::")
                && o.name.contains("::cursor_lb")
                && o.status == ObligationStatus::ProvedAlethe
        }),
        "R6 Rule 1: proved `cursor_lb` auto-invariant MUST be recorded as ProvedAlethe in TrustLedger! obs={:?}",
        mono_ledger
            .obligations
            .iter()
            .map(|o| (&o.name, o.status))
            .collect::<Vec<_>>()
    );

    // =========================================================================
    // P0-2 + Rule 2: True Typed Logic IR — Quantifier Capture Isolation & Strict Name/Type Check!
    // =========================================================================
    let mirror_src = r#"
pub fn mirror(x: i64) -> i64 { return x }
pub fn main() -> i64 { return mirror(0) }
"#;
    for (label, zilp, expect_proved, run_strict) in [
        (
            "fresh_qvar_false",
            "#spec mirror { ensures forall q: i64, result == q }",
            false,
            true,
        ),
        (
            "shadow_param_x_false",
            "#spec mirror { ensures forall x: i64, result == x }",
            false,
            true,
        ),
        (
            "non_capturing_true",
            "#spec mirror { ensures forall y: i64, (y == x) ==> (result == y) }",
            true,
            false,
        ),
        (
            "lexical_shadow_restores_outer_x",
            "#spec mirror { ensures (forall x: i64, x == x) && (result == x) }",
            true,
            false,
        ),
        (
            "unresolved_ident_ensures",
            "#spec mirror { ensures missing == missing }",
            false,
            true,
        ),
        (
            "unknown_quant_type",
            "#spec mirror { ensures forall z: UnlistedType, z == z }",
            false,
            true,
        ),
    ] {
        let configs: Vec<(&str, &ProveCliOptions)> = if run_strict {
            vec![("z3", &z3_opts), ("strict", &strict_opts)]
        } else {
            vec![("z3", &z3_opts)]
        };
        for (tag, opts) in configs {
            let rep = prove_source(
                &format!("r6_p02_mirror_{label}_{tag}"),
                mirror_src,
                Some(zilp),
                opts,
            );
            let expected = if expect_proved {
                ProveVerdict::Proved
            } else {
                ProveVerdict::Failed
            };
            assert_eq!(
                rep.verdict(),
                Some(expected),
                "R6 P0-2 `{label}` ({tag}) expected {expected:?}, got {:?}, obs={:?}",
                rep.verdict(),
                rep.proved.as_ref().map(|p| &p.trust_ledger.obligations)
            );
            if !expect_proved {
                assert_eq!(
                    find_ob(&rep, "spec_clause::mirror::ensures_0"),
                    ObligationStatus::Failed,
                    "R6 P0-2 `{label}` ({tag}) MUST be `Failed` (not Unsupported/Proved)!"
                );
            }
        }
    }

    // Internal field symbol capture (`forall cell_value: i64, result == cell_value`) MUST FAIL!
    let cell_src = r#"
pub struct Cell { pub value: i64 }
pub fn get_val(cell: Cell^) -> i64 { return cell.value }
pub fn main() -> i64 {
    let c = Cell { value: 1 }
    return get_val(c^)
}
"#;
    let r_cell_cap = prove_source(
        "r6_p02_field_capture",
        cell_src,
        Some("#spec get_val { ensures forall cell_value: i64, result == cell_value }"),
        &strict_opts,
    );
    assert_eq!(
        r_cell_cap.verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-2 `forall cell_value: i64, result == cell_value` MUST FAIL (no field capture)!"
    );

    // Inline `#assert` unresolved ident, unknown type, and type mismatch MUST ALL FAIL!
    for (label, assert_expr) in [
        ("missing_ident", "missing == missing"),
        ("unknown_type", "forall x: UnlistedType, x == x"),
        ("type_mismatch", "true + 1 == 2"),
    ] {
        let src = format!(
            "pub fn bad_inline() -> i64 {{\n    #assert {assert_expr}\n    return 0\n}}\npub fn main() -> i64 {{ return 0 }}\n"
        );
        let rep = prove_source(&format!("r6_p02_inline_{label}"), &src, None, &strict_opts);
        assert_eq!(
            rep.verdict(),
            Some(ProveVerdict::Failed),
            "R6 P0-2 inline `#assert {assert_expr}` MUST FAIL!"
        );
        assert_eq!(
            find_ob(&rep, "stmt::bad_inline::assert_0"),
            ObligationStatus::Failed,
            "R6 P0-2 inline `{label}` obligation status MUST be `Failed`!"
        );
    }

    // Protocol unresolved ident & unknown parameter type MUST FAIL!
    let proto_host_src = r#"
pub fn p_run<@w>(emit: (dyn Fn^(i64) -> bool)@w) -> bool {
    let _ = emit(1)
    return true
}
pub fn main() -> i64 { return 0 }
"#;
    let r_bad_proto_ident = prove_source(
        "r6_p02_proto_missing_ident",
        proto_host_src,
        Some(
            "#protocol BadIdent() { ensures missing == missing }\n#spec p_run { ensures emit satisfies BadIdent() }",
        ),
        &strict_opts,
    );
    assert_eq!(
        r_bad_proto_ident.verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-2 protocol with `missing == missing` MUST FAIL!"
    );
    let r_bad_proto_ty = prove_source(
        "r6_p02_proto_unknown_ty",
        proto_host_src,
        Some(
            "#protocol BadTy(x: UnlistedType) { ensures true }\n#spec p_run { ensures emit satisfies BadTy(1) }",
        ),
        &strict_opts,
    );
    assert_eq!(
        r_bad_proto_ty.verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-2 protocol with `UnlistedType` param MUST FAIL!"
    );

    // =========================================================================
    // P0-3: Normative Body IR `accesses()` / `effects()` Domain Stability!
    // Direct arithmetic expression read (`catalog.value + 0`) AND alias copy (`let c = catalog`)
    // across `yield_now()` MUST be caught; `stable catalog.value` MUST allow proof!
    // =========================================================================
    let p0_3_direct_src = r#"
pub struct @Catalog {
    pub value: i64,
}
pub fn host_mutate<@w>(cat: Catalog@w) {
    cat.value = 99
}
pub fn reader_direct<@w>(catalog: Catalog@w, emit: (dyn Fn^(i64) -> bool)@w) -> i64 {
    let saved = catalog.value + 0
    yield_now()
    let _ = emit(saved)
    return saved
}
pub fn main() -> i64 { return 0 }
"#;
    let p0_3_nostable_zilp = r#"
#spec reader_direct {
    ensures result == old(catalog.value)
}
"#;
    let p0_3_stable_zilp = r#"
#spec reader_direct {
    stable catalog.value
    ensures result == old(catalog.value)
}
"#;
    let r_p03_fail = prove_source(
        "r6_p03_direct_no_stable",
        p0_3_direct_src,
        Some(p0_3_nostable_zilp),
        &strict_opts,
    );
    assert_eq!(
        r_p03_fail.verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-3: `let saved = catalog.value + 0; yield_now(); emit(saved)` WITHOUT `stable` MUST FAIL!"
    );
    assert_eq!(
        find_ob(&r_p03_fail, "stability::reader_direct"),
        ObligationStatus::Failed
    );

    let r_p03_ok = prove_source(
        "r6_p03_direct_with_stable",
        p0_3_direct_src,
        Some(p0_3_stable_zilp),
        &strict_opts,
    );
    assert_eq!(
        r_p03_ok.verdict(),
        Some(ProveVerdict::Proved),
        "R6 P0-3: with `stable catalog.value` MUST PROVE under --strict! failures={:?}",
        r_p03_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // Local alias copy (`let c = catalog; let saved = c.value + 0; yield_now(); return saved`)
    let p0_3_alias_src = r#"
pub struct @Catalog {
    pub value: i64,
}
pub fn host_mutate<@w>(cat: Catalog@w) {
    cat.value = 99
}
pub fn reader_alias<@w>(catalog: Catalog@w) -> i64 {
    let c = catalog
    let saved = c.value + 0
    yield_now()
    return saved
}
pub fn main() -> i64 { return 0 }
"#;
    let r_p03_alias_fail = prove_source(
        "r6_p03_alias_no_stable",
        p0_3_alias_src,
        Some("#spec reader_alias { ensures result == old(catalog.value) }"),
        &strict_opts,
    );
    assert_eq!(
        r_p03_alias_fail.verdict(),
        Some(ProveVerdict::Failed),
        "R6 P0-3: aliased `let c = catalog; let saved = c.value + 0; yield_now()` WITHOUT `stable` MUST FAIL!"
    );
    assert_eq!(
        find_ob(&r_p03_alias_fail, "stability::reader_alias"),
        ObligationStatus::Failed
    );

    // =========================================================================
    // P0-4 + Rule 3: ZERO unstrict / unlogged SMT reasoning in `--strict` mode!
    // Non-identical semantically equivalent filter predicates (`r.seq_no == 1` vs `1 == r.seq_no`)
    // MUST verify under `--strict` AND record a `ProvedAlethe` `model_equiv::` entry in TrustLedger!
    // =========================================================================
    let p0_4_src = r#"
pub struct Row {
    pub seq_no: i64,
}
pub struct @Table {
    pub rows: Vec<Row>,
}
pub fn stream_equiv<@w>(
    tbl: Table@w,
    emit_page: (dyn Fn^(Vec<i64>, bool) -> bool)@w,
) -> bool {
    let total = tbl.rows.len()
    if total == 0 {
        var empty: Vec<i64> = Vec.new()
        if !emit_page(empty, true) { return false }
        return true
    }
    var pos = 0
    while pos < total {
        let limit = if pos + 4 < total { pos + 4 } else { total }
        var page: Vec<i64> = Vec.new()
        var j = pos
        while j < limit {
            let rec = tbl.rows.at(j)
            if rec.seq_no == 1 {
                page.push(rec.seq_no)
            }
            j += 1
        }
        let is_eof = limit == total
        if !emit_page(page, is_eof) { return false }
        pos = limit
        if pos < total { yield_now() }
    }
    return true
}
pub fn main() -> i64 { return 0 }
"#;
    let p0_4_zilp = r#"
#model fn wanted_equiv(rs: Seq<Row>) -> Seq<i64> {
    rs.filter(r => 1 == r.seq_no).map(r => r.seq_no)
}
#protocol EquivStream(expected: Seq<i64>, ok_done: bool) {
    var received = Seq.empty()
    var closed = false
    after[phase=body] emit_page(pg, eof) -> accepted {
        assert !closed
        if accepted {
            received = received ++ pg
            assert received.is_prefix_of(expected)
            if eof {
                assert received == expected
                closed = true
            }
        }
    }
    ensures ok_done ==> (closed && received == expected)
}
#spec stream_equiv {
    stable tbl.rows
    let exp = old(wanted_equiv(tbl.rows^))
    ensures emit_page satisfies EquivStream(expected: exp, ok_done: result)
}
"#;
    let r_p04 = prove_source(
        "r6_p04_strict_model_equiv",
        p0_4_src,
        Some(p0_4_zilp),
        &strict_opts,
    );
    assert_eq!(
        r_p04.verdict(),
        Some(ProveVerdict::Proved),
        "R6 P0-4: symmetric filter (`r.seq_no == 1` vs `1 == r.seq_no`) MUST PROVE under --strict! failures={:?}",
        r_p04.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let p04_ledger = &r_p04.proved.as_ref().unwrap().trust_ledger;
    assert_eq!(
        p04_ledger.smt_trusted_vcs.len(),
        0,
        "R6 Rule 3: ZERO trusted-SMT VCs permitted under --strict!"
    );
    assert!(
        p04_ledger
            .obligations
            .iter()
            .any(|o| o.name.starts_with("model_equiv::stream_equiv::")
                && o.status == ObligationStatus::ProvedAlethe),
        "R6 P0-4: `model_equiv::stream_equiv::...` MUST be logged as ProvedAlethe in TrustLedger! obs={:?}",
        p04_ledger
            .obligations
            .iter()
            .map(|o| (&o.name, o.status))
            .collect::<Vec<_>>()
    );
    assert!(
        p04_ledger
            .smt_checked_proofs
            .iter()
            .any(|p| p.obligation.starts_with("model_equiv::stream_equiv::")),
        "R6 P0-4: `model_equiv` MUST have an Alethe proof record in smt_checked_proofs!"
    );

    // =========================================================================
    // VecCopySummary hardening: prior `.len()` call MUST still prove & log VC,
    // while mutated cached bound (`var n = batch.len(); ... n -= 1`) MUST FAIL!
    // =========================================================================
    let veccopy_valid_src = r#"
pub struct Sink {
    pub matches: Vec<i64>;
    pub prev_count: i64;
}
impl Sink {
    pub fn append_with_prior_len(self~, batch: Vec<i64>) -> i64 {
        self.prev_count = self.matches.len()
        var i: i64 = 0
        while i < batch.len() {
            let id: i64 = batch.at(i).*
            self.matches.push(id)
            i += 1
        }
        return self.prev_count
    }
}
pub fn main() -> i64 { return 0 }
"#;
    let veccopy_zilp = r#"
#spec Sink.append_with_prior_len {
    ensures self.matches.seq() == old(self.matches.seq()) ++ old(batch.seq())
}
"#;
    let r_vc_ok = prove_source(
        "r6_veccopy_prior_len_ok",
        veccopy_valid_src,
        Some(veccopy_zilp),
        &strict_opts,
    );
    assert_eq!(
        r_vc_ok.verdict(),
        Some(ProveVerdict::Proved),
        "R6 VecCopy with prior `self.matches.len()` MUST PROVE under --strict! diags={:?}, failures={:?}",
        r_vc_ok.diagnostics,
        r_vc_ok.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let vc_ledger = &r_vc_ok.proved.as_ref().unwrap().trust_ledger;
    assert!(
        vc_ledger
            .obligations
            .iter()
            .any(|o| o.name.starts_with("vec_copy_summary::")
                && o.status == ObligationStatus::ProvedAlethe),
        "R6 Rule 1: `vec_copy_summary` MUST be logged as ProvedAlethe in TrustLedger! obs={:?}",
        vc_ledger
            .obligations
            .iter()
            .map(|o| (&o.name, o.status))
            .collect::<Vec<_>>()
    );

    let veccopy_bad_bound_src = r#"
pub struct Sink {
    pub matches: Vec<i64>;
}
impl Sink {
    pub fn append_mut_bound(self~, batch: Vec<i64>) {
        var n: i64 = batch.len()
        var i: i64 = 0
        while i < n {
            let id: i64 = batch.at(i).*
            self.matches.push(id)
            i += 1
            n -= 1
        }
    }
}
pub fn main() -> i64 { return 0 }
"#;
    let r_vc_bad = prove_source(
        "r6_veccopy_mutated_bound_bad",
        veccopy_bad_bound_src,
        Some(
            "#spec Sink.append_mut_bound { ensures self.matches.seq() == old(self.matches.seq()) ++ old(batch.seq()) }",
        ),
        &strict_opts,
    );
    assert_eq!(
        r_vc_bad.verdict(),
        Some(ProveVerdict::Failed),
        "R6 VecCopy with mutated cached bound `n -= 1` MUST FAIL! diags={:?}",
        r_vc_bad.diagnostics
    );

    println!(
        "[R6-SOUNDNESS] ALL GPT-6 Round-6 P0-1..P0-4, Rules 1..3, R8 Closure Arity, & VecCopySummary checks VERIFIED/REJECTED!"
    );
}
