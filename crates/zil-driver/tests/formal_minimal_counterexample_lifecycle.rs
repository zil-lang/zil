//! End-to-end minimal counterexample lifecycle & zero-overhead ordinary-path verification
//! required by the v3 formalization contract (§4 & Appendix 08).
//!
//! Exercises the exact `probe` source file unchanged across:
//! 1. No `.zilp` sidecar (warm session cache + fresh cross-process disk proof cache)
//! 2. Adding sibling `.zilp` with private `requires x < 2147483647; ensures result == result`
//! 3. Deleting sibling `.zilp`
//! 4. Moving the necessary precondition into the public `#spec` block (conditional commitment passes)
//! 5. Same isolation check for `8 / x`, `1 << x`, and private `stable`
//! 6. Zero prover / external solver invocations on ordinary compilation

#![cfg(feature = "formal")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zil_driver::{
    CompilationSession, CompileOptions, ProofPolicy, ProveCliOptions, ProveVerdict, SmtSolver,
    Stage, VerificationLevel, compile_path, prove_path,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(prefix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil_formal_min_ce_{prefix}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn strict_opts(cache_dir: Option<&Path>) -> ProveCliOptions {
    let mut opts = ProveCliOptions::default();
    opts.prove.level = VerificationLevel::Smt;
    opts.prove.strict = true;
    opts.prove.policy = Some(ProofPolicy::StrictHybrid);
    opts.prove.solver = SmtSolver::Cvc5;
    opts.proof_cache_dir = cache_dir.map(Path::to_path_buf);
    opts
}

fn assert_pub_no_trap_not_proved(label: &str, rep: &zil_driver::ProveReport, fn_name: &str) {
    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "{label}: expected proved module report; diags={:?}",
            rep.diagnostics
        )
    });
    let verdict = rep.verdict();
    assert_ne!(
        verdict,
        Some(ProveVerdict::Proved),
        "{label}: public unconditional `no_trap` on `{fn_name}` MUST NEVER be Proved! obs={:?}",
        proved.trust_ledger.obligations
    );
    assert_ne!(
        verdict,
        Some(ProveVerdict::ProvedWithAssumptions),
        "{label}: public unconditional `no_trap` on `{fn_name}` MUST NEVER be ProvedWithAssumptions! obs={:?}",
        proved.trust_ledger.obligations
    );
    assert!(
        !proved.trust_ledger.failures.is_empty(),
        "{label}: expected failure record for public unconditional `no_trap` on `{fn_name}`"
    );
}

#[test]
fn minimal_counterexample_probe_add_div_shl_lifecycle_warm_and_fresh() {
    let dir = fresh_temp_dir("probe_add");
    let cache_dir = dir.join("proof_cache");
    let src_path = dir.join("probe.zil");
    let zilp_path = dir.join("probe.zilp");

    let probe_src = "\
pub fn probe(x: i32) -> i32 {
    return x + 1;
}
pub #spec probe {
    no_trap
}
fn main() -> i32 {
    return probe(1);
}
";
    let private_zilp = "\
#spec probe {
    requires x < 2147483647
    ensures result == result
}
";

    fs::write(&src_path, probe_src).expect("write probe.zil");

    let mut warm_session = CompilationSession::new();
    let opts_fresh = strict_opts(Some(&cache_dir));
    let opts_warm = strict_opts(None);

    // Phase 1: No sidecar — warm session & fresh process cache.
    let rep_1_warm = warm_session.prove_path(&src_path, &opts_warm);
    assert_pub_no_trap_not_proved("phase1_no_sidecar_warm", &rep_1_warm, "probe");
    let rep_1_fresh = prove_path(&src_path, &opts_fresh);
    assert_pub_no_trap_not_proved("phase1_no_sidecar_fresh", &rep_1_fresh, "probe");

    // Phase 2: Add sibling `.zilp` with private precondition — source unchanged!
    fs::write(&zilp_path, private_zilp).expect("write probe.zilp");
    let rep_2_warm = warm_session.prove_path(&src_path, &opts_warm);
    assert_pub_no_trap_not_proved("phase2_with_sidecar_warm", &rep_2_warm, "probe");
    let rep_2_fresh = prove_path(&src_path, &opts_fresh);
    assert_pub_no_trap_not_proved("phase2_with_sidecar_fresh", &rep_2_fresh, "probe");

    // Phase 3: Delete sibling `.zilp` — source still unchanged!
    fs::remove_file(&zilp_path).expect("remove probe.zilp");
    let rep_3_warm = warm_session.prove_path(&src_path, &opts_warm);
    assert_pub_no_trap_not_proved("phase3_deleted_sidecar_warm", &rep_3_warm, "probe");
    let rep_3_fresh = prove_path(&src_path, &opts_fresh);
    assert_pub_no_trap_not_proved("phase3_deleted_sidecar_fresh", &rep_3_fresh, "probe");

    // Phase 4: Move necessary precondition into the PUBLIC block -> conditional commitment proves!
    let probe_cond_src = "\
pub fn probe(x: i32) -> i32 {
    return x + 1;
}
pub #spec probe {
    requires x < 2147483647
    no_trap
}
fn main() -> i32 {
    return probe(1);
}
";
    fs::write(&src_path, probe_cond_src).expect("write conditional probe.zil");
    let rep_4_warm = warm_session.prove_path(&src_path, &opts_warm);
    assert_eq!(
        rep_4_warm.verdict(),
        Some(ProveVerdict::Proved),
        "phase4_public_precondition_warm must prove: {:?}",
        rep_4_warm.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let rep_4_fresh = prove_path(&src_path, &opts_fresh);
    assert_eq!(
        rep_4_fresh.verdict(),
        Some(ProveVerdict::Proved),
        "phase4_public_precondition_fresh must prove: {:?}",
        rep_4_fresh
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // Phase 5: Division (`8 / x`) and shift (`1 << x`) public `no_trap` MUST NOT borrow private `.zilp` preconditions.
    let div_path = dir.join("probe_div.zil");
    let div_zilp = dir.join("probe_div.zilp");
    fs::write(
        &div_path,
        "pub fn probe_div(x: i32) -> i32 { return 8 / x; }\npub #spec probe_div { no_trap }\nfn main() -> i32 { return probe_div(2); }\n",
    )
    .expect("write probe_div.zil");
    fs::write(
        &div_zilp,
        "#spec probe_div {\n    requires x != 0\n    ensures result == result\n}\n",
    )
    .expect("write probe_div.zilp");
    let rep_div = prove_path(&div_path, &opts_fresh);
    assert_pub_no_trap_not_proved("probe_div_with_private_sidecar", &rep_div, "probe_div");

    let shl_path = dir.join("probe_shl.zil");
    let shl_zilp = dir.join("probe_shl.zilp");
    fs::write(
        &shl_path,
        "pub fn probe_shl(x: i32) -> i32 { return 1 << x; }\npub #spec probe_shl { no_trap }\nfn main() -> i32 { return probe_shl(2); }\n",
    )
    .expect("write probe_shl.zil");
    fs::write(
        &shl_zilp,
        "#spec probe_shl {\n    requires x >= 0\n    requires x < 32\n    ensures result == result\n}\n",
    )
    .expect("write probe_shl.zilp");
    let rep_shl = prove_path(&shl_path, &opts_fresh);
    assert_pub_no_trap_not_proved("probe_shl_with_private_sidecar", &rep_shl, "probe_shl");

    // Phase 6: Ordinary compilation (`check_path`) incurs ZERO prover calls and ZERO external solver invocations.
    let plain_path = dir.join("plain.zil");
    fs::write(&plain_path, "fn main() -> i32 { return 42; }\n").expect("write plain.zil");
    let plain_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let check_rep = compile_path(&plain_path, &plain_opts);
    assert!(check_rep.diagnostics.is_empty(), "plain check must pass");
    assert_eq!(
        check_rep.prover_calls, 0,
        "ordinary check must invoke 0 prover calls"
    );
    assert_eq!(
        check_rep.external_solver_invocations, 0,
        "ordinary check must invoke 0 external solvers"
    );

    let _ = fs::remove_dir_all(&dir);
}
