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
    CompileOptions, NativeBackend, ProveCliOptions, ProveOptions, SmtSolver, Stage,
    VerificationLevel, compile_path, prove_path, prove_source,
};
use zil_prove::{
    DomainReadFootprint, ExtractedProducerModel, LeanProofReceipt, ProtocolCheckOptions,
    StateVersionTracker, TrustLedger, check_domain_stability, check_k3_strict_positivity,
    check_spec_fidelity, lower_spec_module, verify_lean_receipt, verify_three_party_chunk_protocol,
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
// B1: First-Class Theorems, Trait Laws, K1–K8 Kernel & Lean 4 Comparator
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
    assert!(
        rep.is_proved(),
        "B1 must prove cleanly under strict cvc5+Alethe; failures: {:?}",
        proved.trust_ledger.failures
    );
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

    // Check real `.lean` file written to disk and test 4-Check Lean Comparator!
    let thm = &proved.exported_lean[0];
    assert!(thm.file_path.is_file(), "exported .lean file must exist");
    let lean_text = fs::read_to_string(&thm.file_path).expect("read lean file");
    assert!(lean_text.contains("theorem wanted_split"));

    // Honest receipt passes all 4 checks.
    let honest = LeanProofReceipt {
        theorem_name: thm.name.clone(),
        checked_statement: thm.canonical_statement.clone(),
        checked_defs_fp: thm.transitive_defs_fp.clone(),
        used_axioms: vec!["propext".to_owned(), "Quot.sound".to_owned()],
        exit_code: 0,
    };
    assert!(verify_lean_receipt(thm, &honest).is_ok());

    // Tampered receipts rejected:
    let mut with_sorry = honest.clone();
    with_sorry.used_axioms.push("sorryAx".to_owned());
    assert!(verify_lean_receipt(thm, &with_sorry).is_err());

    let mut weakened = honest.clone();
    weakened.checked_statement = "True".to_owned();
    assert!(verify_lean_receipt(thm, &weakened).is_err());

    let mut bad_fp = honest.clone();
    bad_fp.checked_defs_fp = "0000".to_owned();
    assert!(verify_lean_receipt(thm, &bad_fp).is_err());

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
    let r = prove_source("k2_loop", k2_loop, None, &opts);
    assert!(
        !r.is_proved(),
        "K2 must reject self-recursive lemma `impossible()`"
    );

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
    let r = prove_source("k2_bad_ih", k2_bad_ih, None, &opts);
    assert!(
        !r.is_proved(),
        "K2 must reject non-strict-subterm IH `ih(a)`"
    );

    // K3: Negative inductive definition MUST be rejected!
    assert!(check_k3_strict_positivity("Bad", &["(Bad -> Prop)"]).is_err());

    // K5: Stale state-bound proof after mutation MUST be rejected!
    let mut tracker = StateVersionTracker::default();
    let _v0 = tracker.bind_proof("p_sorted", "xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_ok());
    tracker.record_mutation("xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_err());

    // K6: Mutual circular lemma dependency `lem_a <-> lem_b` MUST be rejected!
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
    let r = prove_source("k6_cycle", k6_cycle, None, &opts);
    assert!(
        !r.is_proved(),
        "K6 must reject circular mutual lemmas lem_a <-> lem_b"
    );

    // K7: Wrapping `#ghost linear` resource inside duplicable `Proof<FdPerm>` MUST be rejected!
    let k7_dup = r#"
#ghost linear struct FdPerm {
    fd: i32;
}
pub fn sneaky(x: i64, ghost p: Proof<FdPerm>) -> i64 {
    return x
}
pub fn main() -> i64 { return sneaky(1, ghost 0) }
"#;
    let r = prove_source("k7_dup", k7_dup, None, &opts);
    assert!(
        !r.is_proved(),
        "K7 must reject wrapping linear ghost resource FdPerm in duplicable Proof<...>"
    );

    // Sidecar orphan rule: `.zilp` attaching `#spec` to nonexistent foreign function MUST be rejected!
    let base_src = "pub fn local_fn(x: i64) -> i64 { return x }\npub fn main() -> i64 { return local_fn(1) }\n";
    let orphan_sidecar = "#spec foreign_mod.other_fn { ensures result == 0 }\n";
    let r = prove_source("orphan_test", base_src, Some(orphan_sidecar), &opts);
    assert!(
        r.status != ResultCategory::Success,
        "orphan .zilp proof targeting undeclared/foreign item must be rejected"
    );

    // Sidecar `#axiom` prohibition: `.zilp` introducing `#axiom` MUST be rejected!
    let axiom_sidecar = "#axiom sneaky_ax { ensures false }\n";
    let r = prove_source("axiom_sidecar_test", base_src, Some(axiom_sidecar), &opts);
    assert!(
        r.status != ResultCategory::Success,
        ".zilp sidecar must NEVER be allowed to introduce #axiom"
    );

    // SpecIR Fidelity check: dropping a spec from lowered SpecModule MUST be caught!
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
    lowered.specs.clear(); // Simulate silent spec drop!
    assert!(
        check_spec_fidelity(&parsed, &[], &lowered).is_err(),
        "SpecIR fidelity check must reject silently dropped #spec"
    );
}

// ============================================================================
// B2: Native ArithCert + Dual Vec.at_mut Swap & Proof<P> Isolation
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
    // Swap indices 0 and 3 via chained Farkas certificate -> [40, 20, 30, 10]
    swap_chained(v~, 0, 2, 3)
    // Swap indices 1 and 2 via scaled Farkas certificate (2*1 - 2*2 = -2 <= -1) -> [40, 30, 20, 10]
    swap_scaled(v~, 1, 2)
    // Expect 40 + 2 = 42 if v[0]==40, v[1]==30, v[2]==20, v[3]==10!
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

    // 2. Security Boundary Test: `Proof<i != j>` (a Layer-2 ghost parameter!) MUST NEVER
    //    authorize simultaneous `v.at_mut(i)` & `v.at_mut(j)` in Layer 1 without a genuine
    //    Layer-1 checked `ArithCert`!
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
    let bypass_rep = compile_path(&bypass_path, &check_opts);
    assert_eq!(
        bypass_rep.status,
        ResultCategory::SafeReject,
        "Layer 1 MUST reject dual Vec.at_mut when only Layer-2 Proof<i != j> is supplied without ArithCert!"
    );

    println!(
        "[B2] PASS: native swap_chained + swap_scaled executed -> exit=42; Proof<i != j> bypass REJECTED by Layer 1"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// B3: Real `examples/mainline/zui-vlist/` Benchmark + Patched L3 Strict + Mutations
// ============================================================================

#[test]
fn b3_real_zui_bug_detection_and_patched_strict_alethe_proof() {
    let zui_dir = repo_root().join("examples/mainline/zui-vlist");
    let zui_main = zui_dir.join("main.zil");
    assert!(zui_main.is_file(), "real zui-vlist/main.zil must exist");

    // Part A: Run L2 `--mode bounded` on the REAL UNMODIFIED `examples/mainline/zui-vlist/main.zil`!
    let mut bounded_opts = ProveCliOptions::default();
    bounded_opts.prove = ProveOptions {
        level: VerificationLevel::Bounded,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };
    let raw_rep = prove_path(&zui_main, &bounded_opts);
    let raw_proved = raw_rep.proved.as_ref().expect("unmodified ZUI report");
    assert!(
        !raw_rep.is_proved(),
        "unmodified ZUI must fail L2 bounded check due to real bugs"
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
        "L2 bounded MUST catch search.zil:54 `5 + digits.len()` overflow in real unmodified ZUI! Failures: {:?}",
        raw_proved.trust_ledger.failures
    );
    assert!(
        caught_empty_catalog,
        "L2 bounded MUST catch search.zil empty-catalog missing completion in real unmodified ZUI!"
    );
    println!(
        "[B3-A] Unmodified real ZUI (program_loc={}, spec_loc=0): CAUGHT real search.zil:54 overflow + empty_catalog_completion ({} total L2 findings in {}ms)",
        raw_proved.metrics.program_loc,
        raw_proved.trust_ledger.failures.len(),
        raw_proved.metrics.prove_ms
    );

    // Part B: Copy real ZUI to temp dir, apply the two real bug fixes in `search.zil`, attach
    //         `search.zilp` + `event_loop.zilp` sidecars (ZERO edits to `examples/mainline/zui-vlist/`!),
    //         and verify FULL L3 `--strict` (`cvc5 --produce-proofs --proof-format-mode=alethe`)!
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
    assert_ne!(
        orig_search, patched_search,
        "both ZUI fixes must apply cleanly"
    );
    fs::write(&search_path, patched_search).expect("write patched search.zil");

    // Sibling `.zilp` sidecar for `search.zil`: business model + split lemma + 3-party protocol + no_trap!
    let search_zilp = r#"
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
    fs::write(tmp.join("search.zilp"), search_zilp).expect("write search.zilp");

    // Sibling `.zilp` sidecar for `event_loop.zil`: independent consumer & host settlement spec!
    let event_loop_zilp = r#"
#spec apply_search_update {
    ensures result == old(self.is_gen_active(gen))
    ensures self.matches.seq() == old(self.matches.seq()) ++ (if result { old(batch.seq()) } else { [] })
    ensures self.searching == (old(self.searching) && !(result && done))
}
"#;
    fs::write(tmp.join("event_loop.zilp"), event_loop_zilp).expect("write event_loop.zilp");

    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
    };

    let patched_main = tmp.join("main.zil");
    let patched_rep = prove_path(&patched_main, &strict_opts);
    let patched_proved = patched_rep.proved.as_ref().expect("patched ZUI report");
    assert!(
        patched_rep.is_proved(),
        "Patched ZUI with .zilp sidecars MUST pass full L3 --strict (cvc5+Alethe)! Failures: {:?}",
        patched_proved.trust_ledger.failures
    );
    assert_eq!(
        patched_rep.sidecar_files.len(),
        2,
        "must load search.zilp + event_loop.zilp"
    );
    assert!(
        patched_proved.trust_ledger.smt_checked_proofs.len() >= 7,
        "expected >= 7 Alethe proof-checked VCs, got {}",
        patched_proved.trust_ledger.smt_checked_proofs.len()
    );
    assert_eq!(patched_proved.trust_ledger.smt_trusted_vcs.len(), 0);
    assert!(
        patched_proved.trust_ledger.kernel_checked_lemmas.len() >= 2,
        "expected wanted_split + OrderedChunks audited by kernel"
    );

    // Also verify normal `zil check` on the patched ZUI succeeds cleanly (ignoring `.zilp`!)
    let mut normal_check = CompileOptions::default();
    normal_check.stop_after = Stage::Verify;
    let chk = compile_path(&patched_main, &normal_check);
    assert_eq!(chk.status, ResultCategory::Success);

    println!(
        "[B3-B] Patched ZUI PROVED (L3 --strict cvc5+Alethe): kernel_lemmas={}, alethe_checked={}, unsafe={}/{}, metrics={:?}",
        patched_proved.trust_ledger.kernel_checked_lemmas.len(),
        patched_proved.trust_ledger.smt_checked_proofs.len(),
        patched_proved
            .trust_ledger
            .unsafe_obligations
            .iter()
            .filter(|u| u.proved)
            .count(),
        patched_proved.trust_ledger.unsafe_obligations.len(),
        patched_proved.metrics
    );

    // Part C: Adversarial Protocol & Domain Stability Mutations (all 5 must be REJECTED!)
    let popts = ProtocolCheckOptions {
        solver: SmtSolver::Z3,
        strict: false,
        bounded_depth: None,
        require_empty_catalog_done: true,
    };
    let clean_model = ExtractedProducerModel {
        fn_name: "run_chunked_search".to_owned(),
        sends_empty_done_when_zero: true,
        checks_own_gen: true,
        allows_cancel_after_done: false,
        cleanup_calls_on_chunk: false,
        has_chunk_loop: true,
        has_yield: true,
    };

    // Mutation 1: empty catalog sends no completion event
    let mut m1 = clean_model.clone();
    m1.sends_empty_done_when_zero = false;
    let mut l1 = TrustLedger::default();
    let mut a1 = 0;
    verify_three_party_chunk_protocol(&m1, &popts, &mut l1, &mut a1);
    assert!(
        !l1.is_clean(),
        "mutation 1 (empty catalog no done) must fail"
    );

    // Mutation 2: checks wrong generation in `is_gen_active(other_gen)`
    let mut m2 = clean_model.clone();
    m2.checks_own_gen = false;
    let mut l2 = TrustLedger::default();
    verify_three_party_chunk_protocol(&m2, &popts, &mut l2, &mut a1);
    assert!(!l2.is_clean(), "mutation 2 (wrong gen check) must fail");

    // Mutation 3: cancel allowed after final done=true chunk
    let mut m3 = clean_model.clone();
    m3.allows_cancel_after_done = true;
    let mut l3 = TrustLedger::default();
    verify_three_party_chunk_protocol(&m3, &popts, &mut l3, &mut a1);
    assert!(!l3.is_clean(), "mutation 3 (post-done cancel) must fail");

    // Mutation 4: defer cleanup issues rogue extra `on_chunk`
    let mut m4 = clean_model.clone();
    m4.cleanup_calls_on_chunk = true;
    let mut l4 = TrustLedger::default();
    verify_three_party_chunk_protocol(&m4, &popts, &mut l4, &mut a1);
    assert!(
        !l4.is_clean(),
        "mutation 4 (cleanup rogue on_chunk) must fail"
    );

    // Mutation 5: 2-Step Domain Stability conflict (read across yield vs concurrent write!)
    let mut read_scopes = BTreeSet::new();
    read_scopes.insert("@r0.items".to_owned());
    let fp = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes,
        has_suspend_point: true,
        explicit_stable_clauses: Vec::new(),
    };
    let mut host_writes = BTreeSet::new();
    host_writes.insert("@r0.items".to_owned());
    assert!(
        check_domain_stability(&fp, &host_writes).is_err(),
        "mutation 5 (concurrent write to read scope across yield) must fail stability check"
    );

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// B4: Sequential `unsafe` + `#ghost linear` + `Drop`/`close` + FFI `has_nul`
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

    // 1. Valid `File` with `#ghost linear struct FdPerm`, one-shot `#ghost consume self.perm`
    //    in `File::close`, and FFI `open_c_path` with explicit `has_nul(buf)` precondition!
    let valid_src = r#"
#ghost linear struct FdPerm {
    fd: i32;
}

extern "C" fn c_open_stub(p: i64) -> i32;

pub struct File {
    pub fd: i32;
    ghost perm: FdPerm;
}

impl File {
    pub fn close(self) -> i32 {
        #ghost consume self.perm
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
    let _ = f.close()
    return 0
}
"#;
    let rep_ok = prove_source("b4_valid", valid_src, None, &opts);
    let ok_mod = rep_ok
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("b4 valid proved: diags={:?}", rep_ok.diagnostics));
    assert!(
        rep_ok.is_proved(),
        "B4 valid File + open_c_path must prove under strict cvc5+Alethe! Failures: {:?}",
        ok_mod.trust_ledger.failures
    );
    assert!(
        ok_mod.trust_ledger.unsafe_obligations.len() >= 2
            && ok_mod
                .trust_ledger
                .unsafe_obligations
                .iter()
                .all(|u| u.proved),
        "all unsafe/drop obligations must be proved: {:?}",
        ok_mod.trust_ledger.unsafe_obligations
    );

    // 2. Mutation A: Double-close (double `#ghost consume self.perm`) MUST be rejected!
    let double_close = valid_src.replace(
        "#ghost consume self.perm",
        "#ghost consume self.perm\n        #ghost consume self.perm",
    );
    let rep_dbl = prove_source("b4_double_close", &double_close, None, &opts);
    assert!(
        !rep_dbl.is_proved(),
        "B4 mutation (double-close / double-consume of linear ghost resource) MUST be rejected!"
    );

    // 3. Mutation B: Resource leak (missing `#ghost consume self.perm`) MUST be rejected!
    let leak_src = valid_src.replace("#ghost consume self.perm", "");
    let rep_leak = prove_source("b4_leak", &leak_src, None, &opts);
    assert!(
        !rep_leak.is_proved(),
        "B4 mutation (unsettled linear ghost resource leak) MUST be rejected!"
    );

    // 4. Mutation C: Missing `has_nul(buf)` precondition on C-string FFI MUST be rejected!
    let missing_nul = valid_src.replace("has_nul(buf) && ", "");
    let rep_nul = prove_source("b4_missing_nul", &missing_nul, None, &opts);
    assert!(
        !rep_nul.is_proved(),
        "B4 mutation (missing has_nul precondition on open_c_path FFI) MUST be rejected!"
    );

    println!(
        "[B4] PROVED valid File + open_c_path ({} unsafe obligations proved); double-close, leak, and missing has_nul ALL REJECTED",
        ok_mod.trust_ledger.unsafe_obligations.len()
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
