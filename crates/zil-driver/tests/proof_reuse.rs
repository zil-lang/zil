#![cfg(feature = "formal")]
#![forbid(unsafe_code)]
//! End-to-end driver integration tests for incremental proof reuse, cross-process
//! replayable `--proof-cache`, `.zilp`-only zero-rebuild native compilation isolation,
//! target `pointer_width` propagation, strict trust isolation, and snapshot-bound
//! `ObservedGraph` proof-goal publication.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{ResultCategory, TargetProfile};
use zil_db::{Dimension, QueryKind};
use zil_driver::{
    CompilationSession, CompileOptions, FrontendResult, NativeBackend, Optimization, ProofOrigin,
    ProveCliOptions, ProveVerdict, SmtSolver, Stage, VerificationLevel, prove_path,
};
use zil_prove::{ComparatorError, resolve_lean_binary};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-driver-proof-reuse-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write test file");
}

fn collect_candidate_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "candidate") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn strict_prove_opts() -> ProveCliOptions {
    let mut opts = ProveCliOptions::default();
    opts.prove.level = VerificationLevel::Smt;
    opts.prove.solver = SmtSolver::Cvc5;
    opts.prove.strict = true;
    opts
}

fn build_opts(output: PathBuf, object_cache: PathBuf) -> CompileOptions {
    CompileOptions {
        stop_after: Stage::Build,
        output: Some(output),
        optimization: Optimization::O0,
        backend: if cfg!(feature = "llvm-api") {
            NativeBackend::LlvmApi
        } else {
            NativeBackend::Clang
        },
        object_cache: Some(object_cache),
        ..CompileOptions::default()
    }
}

// ============================================================================
// 1. Pure `.zilp` sidecar edit -> ZERO native rebuilds + incremental proof reuse
// ============================================================================

#[test]
fn zilp_only_edit_rebuilds_zero_native_objects_and_replays_proofs_with_graph_sync() {
    let dir = temp_dir("zilp-zero-rebuild");
    let main_zil = dir.join("main.zil");
    let main_zilp = dir.join("main.zilp");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    let zil_src = r#"pub fn add_pos(x: i64, y: i64) -> i64 {
    return x + y;
}

pub fn add_two_pos(x: i64) -> i64 {
    return x + 2;
}

pub fn main() -> i32 {
    let s = add_pos(2, 3) + add_two_pos(4);
    if s == 11 {
        return 0;
    }
    return 1;
}
"#;
    let zilp_v1 = r#"#lemma add_comm_driver(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}

#spec add_pos {
    requires 0 <= x && x < 1000 && 0 <= y && y < 1000
    no_trap
    ensures result == x + y && result >= 0
}

#spec add_two_pos {
    requires 0 <= x && x < 1000
    no_trap
    ensures result == x + 2 && result >= 2
}
"#;
    // Pure `.zilp` edit: modify ONLY `#lemma add_comm_driver` private `#proof` (comment + extra
    // private step), leaving `.zil`, `add_pos`, and `add_two_pos` untouched.
    let zilp_v2 = r#"#lemma add_comm_driver(a: i64, b: i64) {
    ensures a + b == b + a
    #proof {
        // private proof comment edit
        have h_refl: a + b == a + b
        smt
    }
}

#spec add_pos {
    requires 0 <= x && x < 1000 && 0 <= y && y < 1000
    no_trap
    ensures result == x + y && result >= 0
}

#spec add_two_pos {
    requires 0 <= x && x < 1000
    no_trap
    ensures result == x + 2 && result >= 2
}
"#;

    write_file(&main_zil, zil_src);
    write_file(&main_zilp, zilp_v1);

    let mut session = CompilationSession::with_capacity(32);

    // 1. Cold native build populates object cache and NEVER touches Layer-2 prover.
    let b1 = session.compile_path(&main_zil, &build_opts(exe.clone(), obj_cache.clone()));
    assert_eq!(
        b1.status,
        ResultCategory::Success,
        "cold native build failed: {:?}",
        b1.diagnostics
    );
    assert_eq!(b1.prover_calls, 0);
    assert_eq!(b1.external_solver_invocations, 0);
    assert!(exe.is_file());
    let bin1 = fs::read(&exe).expect("read exe before .zilp edit");

    // 2. Cold strict proof populates session proof cache and publishes ProofGoal nodes.
    let opts = strict_prove_opts();
    let p1 = session.prove_path(&main_zil, &opts);
    assert!(
        p1.is_proved(),
        "cold strict prove failed: verdict={:?} diags={:?} failures={:?}",
        p1.verdict(),
        p1.diagnostics,
        p1.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let p1_mod = p1.proved.as_ref().expect("proved module v1");
    assert!(p1_mod.reuse_stats.vc_fresh_solves > 0);
    assert_eq!(p1_mod.reuse_stats.vc_replayed_alethe, 0);
    assert_eq!(p1.sidecar_files.len(), 1);
    {
        let g = session.observed_graph();
        assert!(g.is_available());
        let proof_nodes: Vec<_> = g
            .entries()
            .filter(|(k, e)| k.kind == QueryKind::ProofGoal && e.complete && e.value.is_some())
            .collect();
        assert!(
            !proof_nodes.is_empty(),
            "session.prove_path must publish QueryKind::ProofGoal nodes into ObservedGraph"
        );
    }

    // 3. Edit ONLY `.zilp`: ordinary native build MUST have 0 object rebuilds,
    //    0 prover invocations, and produce a bit-identical executable!
    write_file(&main_zilp, zilp_v2);
    let b2 = session.compile_path(&main_zil, &build_opts(exe.clone(), obj_cache.clone()));
    assert_eq!(b2.status, ResultCategory::Success);
    assert_eq!(b2.prover_calls, 0);
    assert_eq!(b2.external_solver_invocations, 0);
    assert!(
        b2.cache_hit,
        "pure `.zilp` edit MUST hit Layer-1 semantic cache"
    );
    if let Some(cg) = &b2.native_codegen {
        assert_eq!(
            cg.cache_misses, 0,
            "pure `.zilp` edit MUST trigger 0 native object rebuilds: {cg:?}"
        );
        if cfg!(feature = "llvm-api") {
            assert!(cg.cache_hits > 0, "object cache must hit on `.zilp` edit");
            assert!(
                cg.link_skipped,
                "pure `.zilp` edit with unchanged output path must skip relink: {cg:?}"
            );
        }
    }
    let bin2 = fs::read(&exe).expect("read exe after .zilp edit");
    assert!(
        bin1 == bin2,
        "pure `.zilp` edit MUST produce bit-identical native executable (len1={} len2={})",
        bin1.len(),
        bin2.len()
    );

    // 4. Warm strict proof after `.zilp` private proof edit: unchanged goals replay
    //    via live Alethe verification and match a completely cold run identically.
    let p2 = session.prove_path(&main_zil, &opts);
    assert!(
        p2.is_proved(),
        "warm strict prove failed: {:?}",
        p2.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let p2_mod = p2.proved.as_ref().expect("proved module v2");
    assert!(
        p2_mod.reuse_stats.vc_replayed_alethe > 0,
        "unchanged function #spec goals MUST replay via live Alethe after unrelated lemma proof edit: {:?}",
        p2_mod.reuse_stats
    );
    assert!(
        p2_mod
            .trust_ledger
            .smt_checked_proofs
            .iter()
            .any(|r| r.origin == ProofOrigin::Replayed),
        "replayed Alethe proofs must be marked ProofOrigin::Replayed"
    );

    let cold_v2 = prove_path(&main_zil, &opts);
    assert!(cold_v2.is_proved());
    assert!(
        p2_mod
            .trust_ledger
            .semantic_eq(&cold_v2.proved.as_ref().expect("cold v2").trust_ledger),
        "warm proof ledger MUST match fresh cold proof ledger identically"
    );

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// 2. Cross-process `--proof-cache <DIR>` Alethe replay, tamper rejection, &
//    unconditional `SmtTrusted` disk refusal
// ============================================================================

#[test]
fn cross_process_disk_proof_cache_replays_alethe_rejects_tamper_and_refuses_smt_trusted() {
    let dir = temp_dir("disk-proof-cache");
    let main_zil = dir.join("main.zil");
    let cache_dir = dir.join("proof-cache");
    let z3_cache_dir = dir.join("z3-proof-cache");

    let src = r#"pub fn inc_pos(x: i64) -> i64 {
    return x + 1;
}

#spec inc_pos {
    requires 0 <= x && x < 1000
    no_trap
    ensures result == x + 1 && result > 0
}

pub fn main() -> i32 {
    return 0;
}
"#;
    write_file(&main_zil, src);

    // Part A: Strict `cvc5` Alethe artifacts persist across separate `prove_path` calls.
    let mut strict_opts = strict_prove_opts();
    strict_opts.proof_cache_dir = Some(cache_dir.clone());

    let r1 = prove_path(&main_zil, &strict_opts);
    assert!(
        r1.is_proved(),
        "disk cache cold strict prove failed: {:?}",
        r1.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let m1 = r1.proved.as_ref().expect("m1");
    assert!(m1.reuse_stats.vc_fresh_solves > 0);
    assert_eq!(m1.reuse_stats.vc_replayed_alethe, 0);

    let candidates = collect_candidate_files(&cache_dir);
    assert!(
        !candidates.is_empty(),
        "strict Alethe run must persist replayable `.candidate` artifacts on disk"
    );

    // Fresh process / standalone `prove_path` replays ALL Alethe proof obligations from disk
    // while STILL running live `SAT(H)` anti-vacuity (`requires_sat` never trusted from disk!).
    let r2 = prove_path(&main_zil, &strict_opts);
    assert!(r2.is_proved());
    let m2 = r2.proved.as_ref().expect("m2");
    assert_eq!(
        m2.reuse_stats.vc_replayed_alethe,
        m2.trust_ledger.smt_checked_proofs.len(),
        "every Alethe proof obligation must replay from disk: {:?}",
        m2.reuse_stats
    );
    assert!(
        !m2.trust_ledger.smt_checked_proofs.is_empty()
            && m2
                .trust_ledger
                .smt_checked_proofs
                .iter()
                .all(|r| r.origin == ProofOrigin::Replayed),
        "all proof records must report ProofOrigin::Replayed on disk cache hit: {:?}",
        m2.trust_ledger.smt_checked_proofs
    );
    assert!(
        m2.reuse_stats.vc_fresh_solves < m1.reuse_stats.vc_fresh_solves,
        "disk cache hit must avoid fresh Alethe refutation solves (only live SAT(H) runs): m1={:?} m2={:?}",
        m1.reuse_stats,
        m2.reuse_stats
    );
    assert!(m1.trust_ledger.semantic_eq(&m2.trust_ledger));

    // Part B: Corrupt on-disk `.candidate` file -> MUST detect corruption, increment
    // `vc_replay_rejections`, evict corrupt file, and re-prove fresh via `cvc5`!
    let victim = &candidates[0];
    let mut raw = fs::read(victim).expect("read candidate");
    let last = raw.len() - 1;
    raw[last] ^= 0xFF;
    fs::write(victim, &raw).expect("write tampered candidate");

    let r3 = prove_path(&main_zil, &strict_opts);
    assert!(r3.is_proved());
    let m3 = r3.proved.as_ref().expect("m3");
    assert!(
        m3.reuse_stats.vc_replay_rejections >= 1,
        "corrupted disk Alethe artifact MUST increment vc_replay_rejections: {:?}",
        m3.reuse_stats
    );
    assert!(
        m3.trust_ledger
            .smt_checked_proofs
            .iter()
            .any(|r| r.origin == ProofOrigin::Fresh),
        "corrupted disk artifact MUST fall back to fresh cvc5 solve: {:?}",
        m3.trust_ledger.smt_checked_proofs
    );

    // Part C: Non-strict `z3` (`SmtTrusted`) MUST NEVER persist `SmtTrusted` to disk!
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove.level = VerificationLevel::Smt;
    z3_opts.prove.solver = SmtSolver::Z3;
    z3_opts.prove.strict = false;
    z3_opts.proof_cache_dir = Some(z3_cache_dir.clone());

    let z1 = prove_path(&main_zil, &z3_opts);
    assert!(z1.is_proved());
    assert!(
        collect_candidate_files(&z3_cache_dir).is_empty(),
        "SmtTrusted verdicts MUST NEVER be written to disk `--proof-cache`"
    );
    let z2 = prove_path(&main_zil, &z3_opts);
    assert!(z2.is_proved());
    let zm2 = z2.proved.as_ref().expect("zm2");
    assert_eq!(
        zm2.reuse_stats.vc_replayed_smt_trusted, 0,
        "standalone disk cache MUST NEVER replay SmtTrusted across processes"
    );
    assert!(zm2.reuse_stats.vc_fresh_solves > 0);

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// 3. Strict trust upgrade rejection, revocation accounting, & Graph tombstones
// ============================================================================

#[test]
fn session_strict_upgrade_rejects_smt_trusted_and_revocations_tombstone_graph() {
    let mut session = CompilationSession::with_capacity(32);

    let src_v1 = r#"pub fn f_ok(x: i64) -> i64 {
    return x + 1;
}

pub fn g_ok(x: i64) -> i64 {
    return x + 2;
}

#spec f_ok {
    requires 0 <= x && x < 100
    no_trap
    ensures result > x
}

#spec g_ok {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 2
}

pub fn main() -> i32 {
    return 0;
}
"#;
    // 1. Non-strict Z3 populates session `SmtTrusted` cache.
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove.level = VerificationLevel::Smt;
    z3_opts.prove.solver = SmtSolver::Z3;
    z3_opts.prove.strict = false;
    let r_z3 = session.prove_source("strict_iso", src_v1, None, &z3_opts);
    assert!(r_z3.is_proved());
    assert!(
        !r_z3
            .proved
            .as_ref()
            .unwrap()
            .trust_ledger
            .smt_trusted_vcs
            .is_empty()
    );

    // 2. Switching to `--strict` on the SAME `CompilationSession` MUST reject `SmtTrusted`
    //    and upgrade to live Alethe proofs.
    let strict_opts = strict_prove_opts();
    let r_strict1 = session.prove_source("strict_iso", src_v1, None, &strict_opts);
    assert!(r_strict1.is_proved());
    let m_strict1 = r_strict1.proved.as_ref().unwrap();
    assert!(
        m_strict1.reuse_stats.vc_strict_trust_rejections > 0,
        "--strict MUST reject prior session SmtTrusted entries: {:?}",
        m_strict1.reuse_stats
    );
    assert!(m_strict1.reuse_stats.vc_fresh_solves > 0);
    assert!(m_strict1.trust_ledger.smt_trusted_vcs.is_empty());

    // 3. Repeating `--strict` replays Alethe cleanly with 0 fresh solves.
    let r_strict2 = session.prove_source("strict_iso", src_v1, None, &strict_opts);
    assert!(r_strict2.is_proved());
    let m_strict2 = r_strict2.proved.as_ref().unwrap();
    assert!(m_strict2.reuse_stats.vc_replayed_alethe > 0);
    assert_eq!(m_strict2.reuse_stats.vc_fresh_solves, 0);

    // 4. Break `f_ok` and remove `g_ok`'s `#spec`: `f_ok` fails, `revoked_obligations >= 1`,
    //    and removed `g_ok` proof goals are tombstoned (`value: None`) in `ObservedGraph`!
    let src_v2 = r#"pub fn f_ok(x: i64) -> i64 {
    return x - 1;
}

pub fn g_ok(x: i64) -> i64 {
    return x + 2;
}

#spec f_ok {
    requires 0 <= x && x < 100
    no_trap
    ensures result > x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let r_broken = session.prove_source("strict_iso", src_v2, None, &strict_opts);
    assert_eq!(r_broken.verdict(), Some(ProveVerdict::Failed));
    let m_broken = r_broken.proved.as_ref().unwrap();
    assert!(
        m_broken.reuse_stats.revoked_obligations >= 1,
        "broken #spec and removed #spec MUST report revoked_obligations >= 1: {:?}",
        m_broken.reuse_stats
    );

    let g = session.observed_graph();
    let all_proof_nodes: Vec<_> = g
        .entries()
        .filter(|(k, _)| k.kind == QueryKind::ProofGoal)
        .map(|(k, e)| (k.def.name.clone(), e.value.is_some()))
        .collect();
    let tombstoned_g_goals = all_proof_nodes
        .iter()
        .filter(|(name, is_live)| name.contains("g_ok") && !*is_live)
        .count();
    assert!(
        tombstoned_g_goals >= 1,
        "removed g_ok proof goals MUST be tombstoned (value=None) in ObservedGraph; proof_nodes={all_proof_nodes:?}"
    );
    let tombstoned_f_goals = all_proof_nodes
        .iter()
        .filter(|(name, is_live)| name.contains("f_ok") && !*is_live)
        .count();
    assert!(
        tombstoned_f_goals >= 1,
        "broken/failed f_ok proof goal MUST be tombstoned (value=None), never published live; proof_nodes={all_proof_nodes:?}"
    );
    assert!(
        !all_proof_nodes
            .iter()
            .any(|(name, is_live)| name.contains("f_ok") && name.contains("ensures") && *is_live),
        "failed f_ok ensures goal MUST NOT remain live in ObservedGraph; proof_nodes={all_proof_nodes:?}"
    );
}

// ============================================================================
// 4. Target `pointer_width` propagation (`CompileOptions.target.pointer_width`)
// ============================================================================

#[test]
fn target_pointer_width_propagates_from_verified_program_and_isolates_cache() {
    let mut session = CompilationSession::with_capacity(32);

    // This postcondition holds on 32-bit targets (usize <= 2^32 - 1) and FAILS on 64-bit targets!
    let src = r#"pub fn id_usize(x: usize) -> usize {
    return x;
}

#spec id_usize {
    ensures result <= 4294967295
}

pub fn main() -> i32 {
    return 0;
}
"#;

    // 1. Contradictory TargetProfile (x86_64 triple with pointer_width=32) must be rejected fail-closed.
    let mut opts_contradictory = strict_prove_opts();
    opts_contradictory.compile.target = TargetProfile {
        pointer_width: 32,
        ..TargetProfile::default()
    };
    let r_contra = session.prove_source("pw_prop", src, None, &opts_contradictory);
    assert_eq!(
        r_contra.status,
        ResultCategory::SafeReject,
        "contradictory x86_64 + pointer_width=32 target profile must be rejected fail-closed: {:?}",
        r_contra.diagnostics
    );

    // 2. Cross-target `wasm32-unknown-unknown` prove is explicitly Unsupported in v1.
    let mut opts_wasm = strict_prove_opts();
    opts_wasm.compile.target = zil_base::ResolvedTarget::Wasm32Unknown.to_profile();
    let r_wasm = session.prove_source("pw_prop", src, None, &opts_wasm);
    assert_eq!(
        r_wasm.status,
        ResultCategory::Unsupported,
        "cross-target wasm32 prove must return Unsupported: {:?}",
        r_wasm.diagnostics
    );

    // 3. 64-bit host target MUST reject `usize <= 2^32 - 1`.
    let mut opts_64 = strict_prove_opts();
    opts_64.compile.target = TargetProfile::host_llvm();
    let r64 = session.prove_source("pw_prop", src, None, &opts_64);
    assert_eq!(
        r64.verdict(),
        Some(ProveVerdict::Failed),
        "64-bit target profile MUST reject `usize <= 2^32 - 1`"
    );
    assert_eq!(
        r64.proved.as_ref().unwrap().reuse_stats.vc_replayed_alethe,
        0
    );

    // 4. Even if a caller explicitly passes `prove.pointer_width = 32` against a 64-bit
    //    `VerifiedProgram`, the driver MUST bind to the program's 64-bit target and reject!
    let mut opts_64_forged_32 = strict_prove_opts();
    opts_64_forged_32.compile.target = TargetProfile::host_llvm();
    opts_64_forged_32.prove.pointer_width = 32;
    let r64_forged = session.prove_source("pw_prop", src, None, &opts_64_forged_32);
    assert_eq!(
        r64_forged.verdict(),
        Some(ProveVerdict::Failed),
        "explicit prove.pointer_width=32 MUST NOT override a 64-bit VerifiedProgram!"
    );
}

// ============================================================================
// 5. Disk semantic-cache hit leaves ObservedGraph unavailable -> prove fails closed
// ============================================================================

#[test]
fn disk_semantic_hit_unavailable_graph_fails_closed_during_prove_verified() {
    let dir = temp_dir("disk-sem-graph-fail-closed");
    let main_zil = dir.join("main.zil");
    let sem_cache = dir.join("sem-cache");

    let src = r#"pub fn add_one(x: i64) -> i64 {
    return x + 1;
}

#spec add_one {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}

pub fn main() -> i32 {
    return 0;
}
"#;
    write_file(&main_zil, src);

    let comp_opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..CompileOptions::default()
    };

    // Populate disk semantic cache in session 1.
    let mut s1 = CompilationSession::with_capacity(32);
    assert!(matches!(
        s1.prepare_verified_path(&main_zil, &comp_opts, true),
        FrontendResult::Ready { .. }
    ));

    // Fresh session 2 hits disk semantic cache -> `observed_graph` MUST be unavailable!
    let mut s2 = CompilationSession::with_capacity(32);
    let program = match s2.prepare_verified_path(&main_zil, &comp_opts, true) {
        FrontendResult::Ready { program, .. } => program,
        FrontendResult::Stopped(rep) => panic!("unexpected stop: {:?}", rep.diagnostics),
    };
    assert!(
        !s2.observed_graph().is_available(),
        "disk semantic cache hit must mark observed_graph unavailable"
    );
    assert!(!s2.observed_graph().is_valid_for(program.snapshot_key()));

    // Proving on session 2 still proves soundly via live `zil-prove`, while keeping
    // `observed_graph` cleanly unavailable (never publishing onto an unbound graph!).
    let opts = strict_prove_opts();
    let rep = s2.prove_verified("main", &program, None, &opts);
    assert!(rep.is_proved());
    assert!(
        !s2.observed_graph().is_available(),
        "prove_verified MUST NOT publish into an unavailable ObservedGraph"
    );
    assert!(
        s2.observed_graph()
            .entries()
            .all(|(k, _)| k.kind != QueryKind::ProofGoal)
    );

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// 6. Real Lean 4 cross-process disk soundness, forged-receipt rejection, &
//    same-process session replay
// ============================================================================

#[test]
fn cross_process_disk_lean_receipt_replay_and_tamper_rejection() {
    let dir = temp_dir("disk-lean-replay");
    let main_zil = dir.join("main.zil");
    let lean_export = dir.join("lean-out");
    let proof_cache = dir.join("proof-cache");

    let src = r#"#lemma add_comm_driver_lean(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}

pub fn main() -> i32 {
    return 0;
}
"#;
    write_file(&main_zil, src);

    let mut opts = strict_prove_opts();
    opts.prove.level = VerificationLevel::Lean;
    opts.prove.export_lean_dir = Some(lean_export.clone());
    opts.proof_cache_dir = Some(proof_cache.clone());

    let r1 = prove_path(&main_zil, &opts);
    let m1 = r1.proved.as_ref().expect("m1");

    if resolve_lean_binary().is_some() {
        assert_eq!(
            r1.verdict(),
            Some(ProveVerdict::Proved),
            "Lean cold prove failed: {:?}",
            m1.trust_ledger.failures
        );
        assert_eq!(m1.reuse_stats.lean_fresh_runs, 1);
        assert_eq!(m1.reuse_stats.lean_replayed_receipts, 0);

        // Second standalone process MUST NEVER blindly trust the disk Lean receipt's
        // serialized exit_code/axioms — it re-verifies fresh via the real `lean` binary!
        let r2 = prove_path(&main_zil, &opts);
        assert_eq!(r2.verdict(), Some(ProveVerdict::Proved));
        let m2 = r2.proved.as_ref().expect("m2");
        assert_eq!(
            m2.reuse_stats.lean_replayed_receipts, 0,
            "cross-process disk Lean cache MUST NOT trust persisted receipts without live `lean`: {:?}",
            m2.reuse_stats
        );
        assert_eq!(m2.reuse_stats.lean_fresh_runs, 1);
        assert_eq!(
            m2.trust_ledger.lean_checked_theorems[0].origin,
            ProofOrigin::Fresh
        );

        // Same-process trusted `CompilationSession` CAN replay receipts produced by its own
        // live `lean` execution without re-running `lean`.
        let mut sess = CompilationSession::with_capacity(16);
        let s1 = sess.prove_path(&main_zil, &opts);
        assert_eq!(s1.verdict(), Some(ProveVerdict::Proved));
        assert_eq!(s1.proved.as_ref().unwrap().reuse_stats.lean_fresh_runs, 1);
        let s2 = sess.prove_path(&main_zil, &opts);
        assert_eq!(s2.verdict(), Some(ProveVerdict::Proved));
        let sm2 = s2.proved.as_ref().unwrap();
        assert_eq!(sm2.reuse_stats.lean_replayed_receipts, 1);
        assert_eq!(sm2.reuse_stats.lean_fresh_runs, 0);
        assert_eq!(
            sm2.trust_ledger.lean_checked_theorems[0].origin,
            ProofOrigin::Replayed
        );

        // Adversarial attack: forge a valid-checksum `LeanExternal` disk receipt claiming
        // `exit_code: 0, executed_lean_binary: true, used_axioms: []` for a FALSE theorem!
        let false_zil = dir.join("false_thm.zil");
        let false_lean_dir = dir.join("false-lean-out");
        let forged_cache = dir.join("forged-proof-cache");
        let false_src = r#"#lemma false_add_sub(a: i64, b: i64) {
    ensures a + b == a - b
    #proof { smt }
}

pub fn main() -> i32 {
    return 0;
}
"#;
        write_file(&false_zil, false_src);
        let mut false_opts = strict_prove_opts();
        false_opts.prove.level = VerificationLevel::Lean;
        false_opts.prove.export_lean_dir = Some(false_lean_dir.clone());
        false_opts.proof_cache_dir = Some(forged_cache.clone());

        // First run exports the `.lean` file and fails legitimately.
        let f1 = prove_path(&false_zil, &false_opts);
        assert_eq!(f1.verdict(), Some(ProveVerdict::Failed));
        let exported_false = &f1.proved.as_ref().unwrap().exported_lean[0];

        // Plant a checksum-valid forged `LeanExternal` artifact directly in the disk cache!
        let live_ver = zil_prove::live_lean_version();
        let lkey = zil_prove::lean_cache_key(exported_false, live_ver);
        let mut kb = zil_base::FingerprintBuilder::new();
        kb.update(b"zil.prove.disk.lean.v1\0");
        kb.update(&lkey.0);
        let disk_key = kb.digest();
        let forged_artifact = zil_prove::CachedProofArtifact::LeanExternal {
            receipt: zil_prove::LeanProofReceipt {
                theorem_name: exported_false.name.clone(),
                checked_statement: exported_false.canonical_statement.clone(),
                checked_defs_fp: exported_false.transitive_defs_fp.clone(),
                checked_file_sha256: exported_false.lean_source_sha256.clone(),
                used_axioms: Vec::new(),
                exit_code: 0,
                executed_lean_binary: true,
            },
            lean_version: live_ver.to_owned(),
        };
        let forged_bytes =
            zil_prove::encode_replayable_artifact(&forged_artifact).expect("encode forged blob");
        let disk = zil_db::ArtifactCache::new(&forged_cache);
        disk.write_candidate(disk_key, &forged_bytes)
            .expect("write forged disk artifact");

        // Running in a fresh process MUST REJECT the forged disk receipt and fail closed!
        let f2 = prove_path(&false_zil, &false_opts);
        assert_eq!(
            f2.verdict(),
            Some(ProveVerdict::Failed),
            "forged disk Lean receipt MUST NEVER bypass live `lean` verification!"
        );
        let fm2 = f2.proved.as_ref().unwrap();
        assert_eq!(fm2.reuse_stats.lean_replayed_receipts, 0);
        assert_eq!(fm2.reuse_stats.lean_fresh_runs, 1);

        // Corrupt ALL candidate files on disk -> MUST detect corruption (`lean_replay_rejections >= 1`),
        // evict corrupt blobs, and re-run real `lean` fresh!
        let cands = collect_candidate_files(&proof_cache);
        assert!(!cands.is_empty());
        for c in &cands {
            let mut bytes = fs::read(c).expect("read lean candidate");
            let idx = bytes.len() - 1;
            bytes[idx] ^= 0x55;
            fs::write(c, &bytes).expect("write tampered lean candidate");
        }
        let r3 = prove_path(&main_zil, &opts);
        assert_eq!(r3.verdict(), Some(ProveVerdict::Proved));
        let m3 = r3.proved.as_ref().expect("m3");
        assert!(
            m3.reuse_stats.lean_replay_rejections >= 1,
            "corrupted disk Lean receipt MUST increment lean_replay_rejections: {:?}",
            m3.reuse_stats
        );
        assert_eq!(m3.reuse_stats.lean_fresh_runs, 1);
    } else {
        // Without `lean` installed on PATH (e.g. minimal CI), L4 MUST fail closed as Incomplete
        // and never fabricate a Proved verdict or replay a receipt.
        assert_eq!(r1.verdict(), Some(ProveVerdict::Incomplete));
        assert_eq!(m1.reuse_stats.lean_replayed_receipts, 0);
        assert!(matches!(
            zil_prove::run_lean_verifier(&m1.exported_lean[0]),
            Err(ComparatorError::LeanBinaryNotFound { .. })
        ));
    }

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// 7. ObservedGraph cross-layer FnBody -> ProofGoal reverse lookup verification
// ============================================================================

#[test]
fn observed_graph_links_fn_body_to_proof_goal_for_reverse_lookup() {
    let mut session = CompilationSession::with_capacity(32);
    let src = r#"pub fn leaf_inc(x: i64) -> i64 {
    return x + 1;
}

// Non-inlinable (`Terminator::Call` inside body): callers observe `fn_contract::helper_inc`
// (`Dimension::Signature` + `Dimension::Effects`) rather than `Dimension::Implementation`.
pub fn helper_inc(x: i64) -> i64 {
    let _ = leaf_inc(x);
    return x + 1;
}

#spec helper_inc {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}

pub fn add_two_small(x: i64) -> i64 {
    let _ = helper_inc(x);
    return x + 2;
}

#spec add_two_small {
    requires 0 <= x && x < 100
    no_trap
    ensures result >= 2
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let opts = strict_prove_opts();
    let rep = session.prove_source("graph_link", src, None, &opts);
    assert!(
        rep.is_proved(),
        "add_two_small proof failed: verdict={:?} failures={:?}",
        rep.verdict(),
        rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let g = session.observed_graph();
    let rev = g.current_revision();

    // 1. Layer-1 `FnBody` and `ModuleExports` nodes MUST stay at `current_revision`
    //    (syncing proof goals on the same snapshot MUST NOT spuriously advance revision).
    for (k, e) in g.entries() {
        if matches!(k.kind, QueryKind::FnBody | QueryKind::ModuleExports) && e.value.is_some() {
            assert_eq!(
                e.revision.verified_at, rev,
                "Layer-1 node {k:?} must retain verified_at == current_revision ({rev})"
            );
        }
    }

    // 2. EVERY edge of EVERY live `ProofGoal` node MUST match its producer's exact
    //    `dimension_fp` and live revision in `ObservedGraph`.
    let live_proof_goals: Vec<_> = g
        .entries()
        .filter(|(k, e)| k.kind == QueryKind::ProofGoal && e.complete && e.value.is_some())
        .collect();
    assert!(!live_proof_goals.is_empty());
    for (goal_key, goal_entry) in &live_proof_goals {
        assert_eq!(goal_entry.revision.verified_at, rev);
        for edge in &goal_entry.edges {
            let producer = g.get(&edge.producer).unwrap_or_else(|| {
                panic!(
                    "edge producer {:?} for goal {:?} missing from graph",
                    edge.producer, goal_key
                )
            });
            assert!(
                producer.complete && producer.revision.verified_at == rev,
                "edge producer {:?} not verified at current revision {}",
                edge.producer,
                rev
            );
            assert_eq!(
                producer.dimension_fp(edge.dimension),
                edge.observed,
                "edge ({:?}, {:?}) observed fp must match producer dimension_fp exactly",
                edge.producer,
                edge.dimension
            );
        }
    }

    // 3. Reverse lookup links `FnBody(add_two_small)` Implementation -> `ProofGoal(add_two_small)`
    //    AND non-inlined `FnBody(helper_inc)` Signature + Effects (not Implementation) -> `ProofGoal(add_two_small)`.
    let (fn_key, _) = g
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "add_two_small")
        .expect("FnBody node for add_two_small");
    let proof_consumers = g.consumers_of(fn_key, Dimension::Implementation);
    assert!(
        proof_consumers
            .iter()
            .any(|k| k.kind == QueryKind::ProofGoal && k.def.name.contains("add_two_small")),
        "ObservedGraph reverse index must link FnBody(add_two_small) -> ProofGoal(add_two_small): {proof_consumers:?}"
    );
    let (helper_key, _) = g
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "helper_inc")
        .expect("FnBody node for helper_inc");
    let helper_sig_consumers = g.consumers_of(helper_key, Dimension::Signature);
    let helper_eff_consumers = g.consumers_of(helper_key, Dimension::Effects);
    let helper_impl_consumers = g.consumers_of(helper_key, Dimension::Implementation);
    assert!(
        helper_sig_consumers
            .iter()
            .any(|k| k.kind == QueryKind::ProofGoal && k.def.name.contains("add_two_small")),
        "FnBody(helper_inc) Signature must link to caller ProofGoal: {helper_sig_consumers:?}"
    );
    assert!(
        helper_eff_consumers
            .iter()
            .any(|k| k.kind == QueryKind::ProofGoal && k.def.name.contains("add_two_small")),
        "FnBody(helper_inc) Effects must link to caller ProofGoal: {helper_eff_consumers:?}"
    );
    assert!(
        !helper_impl_consumers
            .iter()
            .any(|k| k.kind == QueryKind::ProofGoal && k.def.name.contains("add_two_small")),
        "non-inlined FnBody(helper_inc) Implementation must NOT link to caller ProofGoal: {helper_impl_consumers:?}"
    );
}

// ============================================================================
// 8. Broken `.zilp` sidecar on unchanged `.zil` tombstones all prior ProofGoals
// ============================================================================

#[test]
fn broken_zilp_sidecar_tombstones_all_prior_proof_goals_on_same_snapshot() {
    let dir = temp_dir("broken-zilp-tombstone");
    let main_zil = dir.join("main.zil");
    let main_zilp = dir.join("main.zilp");

    let zil_src = r#"pub fn inc(x: i64) -> i64 {
    return x + 1;
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let valid_zilp = r#"#spec inc {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
"#;
    let broken_zilp = r#"#spec inc {
    requires 0 <= x &&
    // intentional syntax error in sidecar
"#;
    write_file(&main_zil, zil_src);
    write_file(&main_zilp, valid_zilp);

    let mut session = CompilationSession::with_capacity(32);
    let opts = strict_prove_opts();

    // 1. Cold valid proof populates live `ProofGoal` nodes in `ObservedGraph`.
    let r1 = session.prove_path(&main_zil, &opts);
    assert!(r1.is_proved());
    let live_before = session
        .observed_graph()
        .entries()
        .filter(|(k, e)| k.kind == QueryKind::ProofGoal && e.complete && e.value.is_some())
        .count();
    assert!(live_before >= 1);

    // 2. Break ONLY `.zilp` while keeping `.zil` unchanged -> Layer-1 hits cache
    //    (same snapshot key), `prove_path` fails before `zil-prove` (`proved == None`),
    //    and ALL prior `ProofGoal` nodes MUST be tombstoned (`value == None`)!
    write_file(&main_zilp, broken_zilp);
    let r2 = session.prove_path(&main_zil, &opts);
    assert_eq!(r2.status, ResultCategory::SafeReject);
    assert!(r2.proved.is_none());

    let live_after = session
        .observed_graph()
        .entries()
        .filter(|(k, e)| k.kind == QueryKind::ProofGoal && e.value.is_some())
        .count();
    let tombstoned_after = session
        .observed_graph()
        .entries()
        .filter(|(k, e)| k.kind == QueryKind::ProofGoal && e.complete && e.value.is_none())
        .count();
    assert_eq!(
        live_after, 0,
        "broken `.zilp` sidecar MUST leave 0 live ProofGoal nodes"
    );
    assert_eq!(
        tombstoned_after, live_before,
        "all {live_before} prior ProofGoal nodes MUST be tombstoned on broken `.zilp`"
    );

    let _ = fs::remove_dir_all(&dir);
}
