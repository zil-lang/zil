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
    ComparatorError, DomainReadFootprint, LeanProofReceipt, PROTOCOL_EXTRACTOR_ADAPTER_LOC,
    StateVersionTracker, TrustLedger, check_domain_stability, check_k3_strict_positivity,
    check_spec_fidelity, lower_spec_module, run_lean_verifier, verify_lean_receipt,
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
    let caught_empty_catalog =
        raw_proved.trust_ledger.failures.iter().any(|f| {
            f.obligation.contains("empty_catalog_completion") && f.phase == "async-protocol"
        });
    assert!(
        caught_prefix_overflow,
        "L3 --strict MUST catch search.zil:54 `5 + digits.len()` overflow! failures={:?}",
        raw_proved.trust_ledger.failures
    );
    assert!(
        caught_empty_catalog,
        "L3 --strict MUST catch search.zil empty-catalog missing completion! failures={:?}",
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
    assert_eq!(patched_proved.metrics.spec_loc, 45);
    assert_eq!(patched_proved.metrics.manual_proof_loc, 14);
    assert_eq!(
        patched_proved.metrics.verifier_adapter_loc, PROTOCOL_EXTRACTOR_ADAPTER_LOC,
        "honest non-zero verifier_adapter_loc disclosure required"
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
        let rep = prove_source("b3_sync_defer_on_chunk", sync_defer_src, None, &strict_opts);
        let proved = rep.proved.as_ref().unwrap_or_else(|| {
            panic!(
                "sync defer mutation should pass Layer 1; diags={:?}",
                rep.diagnostics
            )
        });
        assert!(
            !rep.is_proved()
                && proved.trust_ledger.failures.iter().any(|f| {
                    f.obligation.contains("gen_check_and_cleanup_discipline")
                        && f.counterexample
                            .as_deref()
                            .is_some_and(|c| c.contains("cleanup_called_on_chunk () Bool true"))
                }),
            "Layer 2 MUST reject `with sync` `on_chunk` inside `defer` with counterexample `cleanup_called_on_chunk = true`! failures={:?}",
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

    // 12. Scoped 2-Step Domain Stability check: unrelated `stable` MUST be REJECTED,
    //     matching `stable catalog.items` accepted!
    let mut read_scopes = BTreeSet::new();
    read_scopes.insert("@r0.items".to_owned());
    let mut host_writes = BTreeSet::new();
    host_writes.insert("@r0.items".to_owned());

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
        "P0-4: unrelated `stable` declaration MUST NOT bypass conflicting `@r0.items` stability!"
    );

    let fp_matching = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes,
        has_suspend_point: true,
        explicit_stable_clauses: vec!["catalog.items".to_owned()],
    };
    assert!(check_domain_stability(&fp_matching, &host_writes).is_ok());

    println!(
        "[B3-C] ALL 11 real .zil/.zilp source mutations + scoped stability checks REJECTED/VERIFIED!"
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
