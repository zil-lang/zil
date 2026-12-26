use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use zil_base::{FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{CancellationToken, CompilationSession, CompileOptions, CompileReport, Stage};

fn make_unit(name: &str, src: String) -> SourceUnit {
    SourceUnit::new(FileId(0), ModuleId(0), name.to_string(), src)
}

fn compile_src(
    session: &mut CompilationSession,
    unit: &SourceUnit,
    options: &CompileOptions,
) -> CompileReport {
    session.compile_source_with_observer(unit, options, &mut |_| {})
}

fn generate_n_fn_program(n: usize, extra_delta: i32) -> String {
    let mut out = String::with_capacity(n * 96);
    for i in 0..n {
        out.push_str(&format!(
            "fn work_{i}(x: i32) -> i32 {{\n    let a: i32 = x + {i};\n    let b: i32 = a + {extra_delta};\n    if b > 0 {{ return b; }} else {{ return a; }}\n}}\n"
        ));
    }
    out.push_str("pub fn main() -> i32 {\n    var acc: i32 = 0;\n");
    for i in 0..n.min(64) {
        out.push_str(&format!("    acc = acc + work_{i}(acc);\n"));
    }
    out.push_str("    return acc;\n}\n");
    out
}

#[test]
fn c1_budget_exhaustion_is_resource_limit_never_safe_reject_across_paths() {
    // Legal multi-block program that requires >5 solver/checker steps.
    let legal_v1 = r#"
fn compute(x: i32) -> i32 {
    var acc: i32 = x;
    var i: i32 = 0;
    while i < 10 {
        acc = acc + i;
        i = i + 1;
    }
    return acc;
}
pub fn main() -> i32 {
    return compute(1) + compute(2);
}
"#;
    let legal_v2 = r#"
fn compute(x: i32) -> i32 {
    var acc: i32 = x;
    var i: i32 = 0;
    while i < 10 {
        acc = acc + i + 1;
        i = i + 1;
    }
    return acc;
}
pub fn main() -> i32 {
    return compute(1) + compute(2);
}
"#;
    // Genuine borrow conflict (mutably borrow `x` while shared borrow `r` is still used).
    let borrow_conflict = r#"
pub fn main() -> i32 {
    var x: i32 = 1;
    let r: i32^ = x^;
    let m: i32~ = x~;
    m.* = 2;
    return r.*;
}
"#;

    let mut session = CompilationSession::new();

    // 1. Cold compile with tight analysis step budget -> ResourceLimit (NEVER SafeReject).
    let mut tight_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    tight_opts.limits.max_analysis_steps = 5;
    let r_cold_limit = compile_src(
        &mut session,
        &make_unit("main.zil", legal_v1.into()),
        &tight_opts,
    );
    assert_eq!(
        r_cold_limit.status,
        ResultCategory::ResourceLimit,
        "legal program with insufficient solver budget must be ResourceLimit, got: {:?}",
        r_cold_limit.diagnostics
    );
    assert!(
        r_cold_limit
            .diagnostics
            .iter()
            .any(|d| d.category == ResultCategory::ResourceLimit && d.code == "E-RESOURCE-LIMIT"),
        "expected E-RESOURCE-LIMIT diagnostic, got: {:?}",
        r_cold_limit.diagnostics
    );
    assert!(
        !r_cold_limit
            .diagnostics
            .iter()
            .any(|d| d.code == "E-SAFETY-SOLVE" || d.code == "E-SAFETY-CHECK"),
        "budget exhaustion must NEVER be disguised as E-SAFETY-SOLVE/E-SAFETY-CHECK"
    );

    // 2. Same legal program with sufficient budget -> Success + independent verification.
    let normal_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let r_ok = compile_src(
        &mut session,
        &make_unit("main.zil", legal_v1.into()),
        &normal_opts,
    );
    assert_eq!(
        r_ok.status,
        ResultCategory::Success,
        "{:?}",
        r_ok.diagnostics
    );
    assert_eq!(r_ok.verification_runs, 1);

    // 3. Incremental edit on the warmed session with tight budget -> still ResourceLimit
    //    (and must NOT trigger a fallback rebuild that turns it into SafeReject).
    let r_inc_limit = compile_src(
        &mut session,
        &make_unit("main.zil", legal_v2.into()),
        &tight_opts,
    );
    assert_eq!(
        r_inc_limit.status,
        ResultCategory::ResourceLimit,
        "incremental edit hitting budget must be ResourceLimit, got: {:?}",
        r_inc_limit.diagnostics
    );
    assert!(
        r_inc_limit
            .diagnostics
            .iter()
            .all(|d| d.category == ResultCategory::ResourceLimit),
    );

    // 4. Genuine borrow conflict with normal budget -> SafeReject.
    let r_conflict = compile_src(
        &mut session,
        &make_unit("main.zil", borrow_conflict.into()),
        &normal_opts,
    );
    assert_eq!(
        r_conflict.status,
        ResultCategory::SafeReject,
        "genuine borrow conflict must remain SafeReject"
    );
    assert!(
        r_conflict
            .diagnostics
            .iter()
            .any(|d| d.code == "E-SAFETY-SOLVE" && d.category == ResultCategory::SafeReject),
        "expected E-SAFETY-SOLVE diagnostic, got: {:?}",
        r_conflict.diagnostics
    );

    // 5. Sweep step budgets 1..=40 on legal program: every point must be ONLY
    //    `ResourceLimit` or `Success` — NEVER `SafeReject`!
    for steps in 1..=40 {
        let mut sweep_opts = normal_opts.clone();
        sweep_opts.limits.max_analysis_steps = steps;
        let r = compile_src(
            &mut session,
            &make_unit("main.zil", legal_v1.into()),
            &sweep_opts,
        );
        assert!(
            matches!(
                r.status,
                ResultCategory::ResourceLimit | ResultCategory::Success
            ),
            "legal program at max_analysis_steps={steps} returned forbidden status {:?}: {:?}",
            r.status,
            r.diagnostics
        );
    }
}

#[test]
fn c2_deterministic_barrier_prevents_verify_entry_and_preserves_session_integrity() {
    let src_v1 = generate_n_fn_program(64, 1);
    let src_v2 = generate_n_fn_program(64, 2);

    let mut session = CompilationSession::new();
    let normal_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // Establish a clean verified baseline + observed graph.
    let r_base = compile_src(
        &mut session,
        &make_unit("main.zil", src_v1.clone()),
        &normal_opts,
    );
    assert_eq!(r_base.status, ResultCategory::Success);
    assert_eq!(r_base.verification_runs, 1);
    let baseline_rev = session.observed_graph().current_revision();
    assert!(session.observed_graph().is_available());

    // Deterministically cancel via a 2-thread Barrier at EACH stage boundary before Verify:
    //   - Phase::Parse   (before Types / Analyze / Verify)
    //   - Phase::Types   (before Analyze / Verify)
    //   - Phase::Analyze (immediately before Verify!)
    for trigger_phase in [Phase::Parse, Phase::Types, Phase::Analyze] {
        let cancel = CancellationToken::new();
        let cancel_worker = cancel.clone();
        let enter_barrier = Arc::new(Barrier::new(2));
        let done_barrier = Arc::new(Barrier::new(2));
        let enter_bg = Arc::clone(&enter_barrier);
        let done_bg = Arc::clone(&done_barrier);

        let canceller = std::thread::spawn(move || {
            enter_bg.wait();
            cancel_worker.cancel();
            done_bg.wait();
        });

        let opts = CompileOptions {
            stop_after: Stage::Verify,
            cancellation: cancel,
            ..CompileOptions::default()
        };
        let mut fired = false;
        let r_cancelled = session.compile_source_with_observer(
            &make_unit("main.zil", src_v2.clone()),
            &opts,
            &mut |ev| {
                if !fired && ev.phase == trigger_phase {
                    fired = true;
                    enter_barrier.wait();
                    done_barrier.wait();
                }
            },
        );
        canceller.join().expect("canceller thread");

        assert!(fired, "barrier must have fired on {trigger_phase:?}");
        assert_eq!(
            r_cancelled.status,
            ResultCategory::Cancelled,
            "cancellation at {trigger_phase:?} must return Cancelled"
        );
        assert_eq!(
            r_cancelled.verification_runs, 0,
            "cancelled task before Verify ({trigger_phase:?}) MUST NOT complete Verify"
        );
        assert_eq!(
            r_cancelled.verification_attempts, 0,
            "cancelled task before Verify ({trigger_phase:?}) MUST NOT even enter Verify"
        );
        // Must NOT have committed partial snapshots or corrupted the baseline observed graph.
        assert!(session.observed_graph().is_available());
        assert_eq!(
            session.observed_graph().current_revision(),
            baseline_rev,
            "cancelled request at {trigger_phase:?} must not mutate observed graph revision"
        );
    }

    // Subsequent valid request on the exact same session executes full independent verification.
    let r_next = compile_src(&mut session, &make_unit("main.zil", src_v2), &normal_opts);
    assert_eq!(r_next.status, ResultCategory::Success);
    assert_eq!(r_next.verification_runs, 1);
    assert_eq!(r_next.verification_attempts, 1);
    assert!(session.observed_graph().is_available());
    assert!(session.observed_graph().current_revision() > baseline_rev);
}

#[test]
fn c2_seven_hundred_fn_project_cancels_timely_with_zero_spurious_verify_runs() {
    let mut session = CompilationSession::new();
    let normal_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // 20 consecutive stale requests cancelled right before Verify (at Parse/Types/Analyze)
    // on a 700-function project -> 0/20 may enter Verify!
    let mut total_verify_runs = 0usize;
    let mut total_verify_attempts = 0usize;
    let mut cancel_latencies_us = Vec::with_capacity(20);
    let phases = [Phase::Parse, Phase::Types, Phase::Analyze];

    for i in 0..20usize {
        let src = generate_n_fn_program(700, i as i32);
        let cancel = CancellationToken::new();
        let cancel_obs = cancel.clone();
        let trigger = phases[i % phases.len()];
        let mut cancelled_at: Option<Instant> = None;

        let opts = CompileOptions {
            stop_after: Stage::Verify,
            cancellation: cancel,
            ..CompileOptions::default()
        };
        let r =
            session.compile_source_with_observer(&make_unit("big.zil", src), &opts, &mut |ev| {
                if cancelled_at.is_none() && ev.phase == trigger {
                    cancel_obs.cancel();
                    cancelled_at = Some(Instant::now());
                }
            });
        let latency = cancelled_at
            .expect("trigger observer must fire")
            .elapsed()
            .as_micros();
        cancel_latencies_us.push(latency);
        assert_eq!(r.status, ResultCategory::Cancelled);
        total_verify_runs += r.verification_runs;
        total_verify_attempts += r.verification_attempts;
    }
    assert_eq!(
        total_verify_runs, 0,
        "0 of 20 cancelled 700-fn requests may complete Verify"
    );
    assert_eq!(
        total_verify_attempts, 0,
        "0 of 20 cancelled 700-fn requests may enter Verify"
    );
    let max_latency_us = cancel_latencies_us.iter().copied().max().unwrap_or(0);
    let mut sorted = cancel_latencies_us.clone();
    sorted.sort_unstable();
    let p95_us = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
    eprintln!(
        "[C2 700-fn 20x pre-Verify cancel] verify_runs={total_verify_runs} verify_attempts={total_verify_attempts} p95_cancel_us={p95_us} max_cancel_us={max_latency_us}"
    );
    assert!(
        max_latency_us < 50_000,
        "boundary cancel latency too high: {max_latency_us} us"
    );

    // Concurrent mid-execution cancellation on a 700-function program via timeout token.
    let src_mid = generate_n_fn_program(700, 999);
    let opts_mid = CompileOptions {
        stop_after: Stage::Verify,
        cancellation: CancellationToken::with_timeout(Duration::from_millis(2)),
        ..CompileOptions::default()
    };
    let t_mid = Instant::now();
    let r_mid = compile_src(
        &mut session,
        &make_unit("big.zil", src_mid.clone()),
        &opts_mid,
    );
    let mid_ms = t_mid.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[C2 700-fn 2ms timeout cancel] status={:?} phase={:?} verify_runs={} verify_attempts={} elapsed_ms={:.2}",
        r_mid.status, r_mid.phase, r_mid.verification_runs, r_mid.verification_attempts, mid_ms
    );
    assert!(
        matches!(
            r_mid.status,
            ResultCategory::Cancelled | ResultCategory::Success
        ),
        "timeout cancel must either cancel cleanly or finish cleanly, got {:?}",
        r_mid.status
    );
    if r_mid.status == ResultCategory::Cancelled {
        assert_eq!(r_mid.verification_runs, 0);
    }

    // Final valid request on the 700-function program runs independent Verify cleanly.
    let r_final = compile_src(&mut session, &make_unit("big.zil", src_mid), &normal_opts);
    assert_eq!(r_final.status, ResultCategory::Success);
    assert_eq!(r_final.verification_runs, 1);
    assert_eq!(r_final.total_typeck_fns, 701);
}
