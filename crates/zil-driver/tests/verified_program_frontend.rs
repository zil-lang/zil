//! End-to-end tests for the shared Layer-1 `VerifiedProgram` frontend:
//! - Single-request sharing across multiple consumers (proof/inspector + native `build_verified`)
//! - Optional source retention (`retain_sources = false` releases AST/text for ordinary check/build)
//! - Honest verification attempt, candidate rejection, deployment check, and fallback counters
//! - Fail-closed stopping on bad CT, early stop stages, cancellation, deployment violations,
//!   and poisoned semantic cache recovery.

use std::path::PathBuf;
use std::process::Command;

use zil_base::{AsyncDeploymentPolicy, FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{
    CancellationToken, CodegenOptions, CompilationSession, CompileOptions, FrontendResult,
    NativeBackend, Optimization, Stage, build_verified,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-verified-program-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn single_request_verified_program_serves_inspector_and_native_build() {
    let dir = temp_dir("shared_consumers");
    let helper = dir.join("helper.zil");
    let main_file = dir.join("main.zil");
    std::fs::write(
        &helper,
        "pub #spec add_prop { ensures result == a + b }\npub fn add(a: i32, b: i32) -> i32 { return a + b; }\n",
    )
    .expect("write helper");
    std::fs::write(
        &main_file,
        "import helper;\nfn main() -> i32 { return helper.add(19, 23); }\n",
    )
    .expect("write main");

    let out_bin = dir.join(format!("shared_app{}", std::env::consts::EXE_SUFFIX));
    let opts = CompileOptions {
        stop_after: Stage::Build,
        output: Some(out_bin.clone()),
        backend: if cfg!(feature = "llvm-api") {
            NativeBackend::LlvmApi
        } else {
            NativeBackend::Clang
        },
        optimization: Optimization::O0,
        codegen: CodegenOptions { units: 1, jobs: 1 },
        ..CompileOptions::default()
    };

    let mut session = CompilationSession::new();
    let (program, mut report) = match session.prepare_verified_path(&main_file, &opts, true) {
        FrontendResult::Ready { program, report } => (program, report),
        FrontendResult::Stopped(rep) => {
            panic!("expected Ready, got Stopped: {:#?}", rep.diagnostics)
        }
    };

    // 1. Honest Layer-1 counters: exactly one verification run and attempt, zero prover/solver calls.
    assert_eq!(report.status, ResultCategory::Success);
    assert_eq!(report.verification_runs, 1);
    assert_eq!(report.verification_attempts, 1);
    assert_eq!(report.candidate_rejections, 0);
    assert_eq!(report.full_fallback_rebuilds, 0);
    assert_eq!(report.prover_calls, 0);
    assert_eq!(report.external_solver_invocations, 0);

    // 2. Consumer #1 (formal/inspector consumer): reads frozen unstripped sources, SourceMap, and Body IR.
    let sources = program
        .sources()
        .expect("retain_sources=true must preserve frozen SourceSnapshot");
    assert_eq!(sources.modules().len(), 2);
    assert_eq!(sources.entry_fingerprint(), report.input_fingerprint);
    let fp_before_helper_edit = sources.input_fingerprint();
    let entry_fp_before_helper_edit = sources.entry_fingerprint();
    assert!(
        sources
            .modules()
            .iter()
            .any(|m| m.logical_path == "helper" && m.text.contains("#spec add_prop")),
        "frozen SourceSnapshot must preserve unstripped module text and logical identity"
    );
    let smap = program
        .source_map()
        .expect("retain_sources=true must preserve SourceMap");
    assert_eq!(
        smap.functions.len(),
        program.module().functions.len(),
        "SourceMap must align with verified Body IR functions"
    );

    // 3. Consumer #2 (native backend): borrows the exact same VerifiedProgram without re-verifying.
    build_verified(&program, &opts, &mut report);
    assert_eq!(report.status, ResultCategory::Success);
    assert_eq!(report.verification_runs, 1);
    assert_eq!(report.verification_attempts, 1);
    let run = Command::new(&out_bin).output().expect("run built binary");
    assert_eq!(run.status.code(), Some(42));

    // 3b. build_verified MUST fail closed if options mismatch the VerifiedProgram context or are cancelled.
    let mut mismatched_policy_opts = opts.clone();
    mismatched_policy_opts.async_policy.no_heap = true;
    mismatched_policy_opts.output = Some(dir.join("should_not_exist_policy"));
    let mut mismatch_rep = report.clone();
    build_verified(&program, &mismatched_policy_opts, &mut mismatch_rep);
    assert_eq!(mismatch_rep.status, ResultCategory::SafeReject);
    assert!(
        mismatch_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-VERIFIED-CONTEXT-MISMATCH"),
        "mismatched async_policy must be rejected by build_verified"
    );
    assert!(
        !dir.join("should_not_exist_policy").exists(),
        "mismatched build_verified must not emit output binary"
    );

    let cancel_after_verify = CancellationToken::new();
    cancel_after_verify.cancel();
    let mut cancelled_build_opts = opts.clone();
    cancelled_build_opts.cancellation = cancel_after_verify;
    cancelled_build_opts.output = Some(dir.join("should_not_exist_cancel"));
    let mut cancel_rep = report.clone();
    build_verified(&program, &cancelled_build_opts, &mut cancel_rep);
    assert_eq!(cancel_rep.status, ResultCategory::Cancelled);
    assert!(!dir.join("should_not_exist_cancel").exists());

    // 4. Ordinary check/build path (`retain_sources = false`) releases source/AST memory immediately.
    let res_plain = session.prepare_verified_path(&main_file, &opts, false);
    let FrontendResult::Ready {
        program: plain_prog,
        report: plain_rep,
    } = res_plain
    else {
        panic!("expected Ready on warm resident path");
    };
    assert!(plain_prog.sources().is_none());
    assert!(plain_prog.source_map().is_none());
    assert_eq!(plain_rep.verification_runs, 1);
    assert_eq!(plain_rep.verification_attempts, 1);
    assert!(plain_rep.cache_hit);

    // 5. Editing an imported module (while entry stays identical) MUST change SourceSnapshot::input_fingerprint().
    std::fs::write(
        &helper,
        "pub #spec add_prop { ensures result == a + b }\npub fn add(a: i32, b: i32) -> i32 { return a + b + 0; }\n",
    )
    .expect("edit helper");
    let FrontendResult::Ready {
        program: edited_prog,
        ..
    } = session.prepare_verified_path(&main_file, &opts, true)
    else {
        panic!("expected Ready after helper edit");
    };
    let edited_sources = edited_prog.sources().expect("retained sources");
    assert_eq!(
        edited_sources.entry_fingerprint(),
        entry_fp_before_helper_edit,
        "entry file did not change"
    );
    assert_ne!(
        edited_sources.input_fingerprint(),
        fp_before_helper_edit,
        "whole-snapshot input_fingerprint must reflect edits to imported modules"
    );

    // Verify JSON output includes all honest counter fields.
    let json = plain_rep.to_json();
    for key in [
        "\"verification_runs\":1",
        "\"verification_attempts\":1",
        "\"candidate_rejections\":0",
        "\"deployment_checks\":0",
        "\"full_fallback_rebuilds\":0",
        "\"prover_calls\":0",
        "\"external_solver_invocations\":0",
    ] {
        assert!(json.contains(key), "missing {key} in JSON: {json}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prepare_verified_stops_closed_on_early_stages_cancellation_ct_and_deployment() {
    let valid = SourceUnit::new(FileId(0), ModuleId(0), "ok.zil", "fn main() -> i32 { 7 }");

    // 1. Early stop stages MUST NOT produce VerifiedProgram.
    for stage in [Stage::Parse, Stage::Core, Stage::Types, Stage::Analyze] {
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: stage,
            ..CompileOptions::default()
        };
        match session.prepare_verified_source_with_observer(&valid, &opts, true, &mut |_| {}) {
            FrontendResult::Stopped(rep) => {
                assert_eq!(rep.status, ResultCategory::Success);
                assert_eq!(rep.verification_runs, 0);
                assert_eq!(rep.verification_attempts, 0);
            }
            FrontendResult::Ready { .. } => {
                panic!("stage {stage:?} must not return Ready VerifiedProgram");
            }
        }
    }

    // 2. Cancelled token MUST stop before verification.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut session = CompilationSession::new();
    let cancel_opts = CompileOptions {
        stop_after: Stage::Verify,
        cancellation: cancel,
        ..CompileOptions::default()
    };
    match session.prepare_verified_source_with_observer(&valid, &cancel_opts, true, &mut |_| {}) {
        FrontendResult::Stopped(rep) => {
            assert_eq!(rep.status, ResultCategory::Cancelled);
            assert_eq!(rep.verification_runs, 0);
            assert_eq!(rep.verification_attempts, 0);
        }
        FrontendResult::Ready { .. } => panic!("cancelled request must not return Ready"),
    }

    // 3. Bad CT original import (`import std.nonexistent;`) MUST stop at Ct phase with zero check_module calls.
    let bad_ct = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "bad_ct.zil",
        "import std.nonexistent;\nfn main() -> i32 { return 0; }\n",
    );
    match session.prepare_verified_source_with_observer(
        &bad_ct,
        &CompileOptions::default(),
        true,
        &mut |_| {},
    ) {
        FrontendResult::Stopped(rep) => {
            assert_eq!(rep.status, ResultCategory::SafeReject);
            assert_eq!(rep.phase, Phase::Ct);
            assert_eq!(rep.verification_runs, 0);
            assert_eq!(rep.verification_attempts, 0);
        }
        FrontendResult::Ready { .. } => panic!("bad CT must not return Ready"),
    }

    // 4. Failing deployment policy (--no-heap on Vec allocation) MUST return Stopped, never Ready.
    let heap_src_010 = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "heap.zil",
        "fn main() -> i32 { var v: Vec<i32> = Vec.new(); v.push(1); _ = v.len(); return 0; }\n",
    );
    let no_heap_opts = CompileOptions {
        stop_after: Stage::Verify,
        async_policy: AsyncDeploymentPolicy {
            no_heap: true,
            ..AsyncDeploymentPolicy::default()
        },
        ..CompileOptions::default()
    };
    match session.prepare_verified_source_with_observer(
        &heap_src_010,
        &no_heap_opts,
        true,
        &mut |_| {},
    ) {
        FrontendResult::Stopped(rep) => {
            assert_eq!(rep.status, ResultCategory::SafeReject);
            assert_eq!(rep.phase, Phase::Verify);
            assert_eq!(rep.deployment_checks, 1);
            assert_eq!(rep.verification_attempts, 1);
        }
        FrontendResult::Ready { .. } => {
            panic!("deployment policy violation must not return Ready VerifiedProgram")
        }
    }
}

#[test]
fn poisoned_disk_candidate_counts_rejection_and_two_real_attempts() {
    let dir = temp_dir("poisoned_disk_cand");
    let main_file = dir.join("main.zil");
    let sem_dir = dir.join("sem-cache");
    std::fs::write(&main_file, "fn main() -> i32 { return 11; }\n").expect("write main");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_dir.clone()),
        ..CompileOptions::default()
    };

    // Populate disk semantic cache cleanly.
    let mut s1 = CompilationSession::new();
    let r1 = s1.compile_path(&main_file, &opts);
    assert_eq!(r1.status, ResultCategory::Success);
    assert_eq!(r1.verification_runs, 1);
    assert_eq!(r1.verification_attempts, 1);
    assert_eq!(r1.candidate_rejections, 0);
    assert_eq!(r1.full_fallback_rebuilds, 0);

    // Warm hit from disk cache in a fresh session: 1 verification attempt, 0 rejections.
    let mut s2 = CompilationSession::new();
    let r2 = s2.compile_path(&main_file, &opts);
    assert_eq!(r2.status, ResultCategory::Success);
    assert!(r2.cache_hit);
    assert_eq!(r2.verification_runs, 1);
    assert_eq!(r2.verification_attempts, 1);
    assert_eq!(r2.candidate_rejections, 0);
    assert_eq!(r2.full_fallback_rebuilds, 0);

    // Forge an invalid certificate with a VALID SHA-256 envelope on disk so `check_module`
    // is genuinely invoked on the candidate, rejects it, purges, and re-verifies cleanly.
    let zsem_path = std::fs::read_dir(&sem_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "zsem"))
        .expect("expected .zsem snapshot");
    let raw = std::fs::read(&zsem_path).unwrap();
    let (module, smap, mut cert) =
        zil_ir::body::decode_semantic_candidate(&raw).expect("decode valid zsem");
    cert.functions.clear();
    let forged = zil_ir::body::encode_semantic_candidate(&module, &smap, &cert);
    std::fs::write(&zsem_path, forged).unwrap();

    let mut s_forged = CompilationSession::new();
    let r_healed = s_forged.compile_path(&main_file, &opts);
    assert_eq!(r_healed.status, ResultCategory::Success);
    assert!(!r_healed.cache_hit);
    assert_eq!(
        r_healed.candidate_rejections, 1,
        "forged candidate must increment candidate_rejections"
    );
    assert_eq!(
        r_healed.full_fallback_rebuilds, 1,
        "poisoned semantic cache candidate must record full_fallback_rebuilds == 1"
    );
    assert_eq!(
        r_healed.verification_attempts, 2,
        "must report both the failed candidate check_module attempt and the real rebuild attempt"
    );
    assert_eq!(
        r_healed.verification_runs, 1,
        "exactly one terminal successful check_module run"
    );

    // Edit -> Type error -> Fix -> Restore sequence in a resident session.
    std::fs::write(&main_file, "fn main() -> i32 { return 12; }\n").expect("edit 1");
    let r3 = s2.compile_path(&main_file, &opts);
    assert_eq!(r3.status, ResultCategory::Success);
    assert_eq!(r3.verification_runs, 1);

    std::fs::write(&main_file, "fn main() -> i32 { return true; }\n").expect("type err");
    let r4 = s2.compile_path(&main_file, &opts);
    assert_eq!(r4.status, ResultCategory::SafeReject);
    assert_eq!(r4.phase, Phase::Types);
    assert_eq!(r4.verification_runs, 0);

    std::fs::write(&main_file, "fn main() -> i32 { return 11; }\n").expect("restore");
    let r5 = s2.compile_path(&main_file, &opts);
    assert_eq!(r5.status, ResultCategory::Success);
    assert_eq!(r5.verification_runs, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn telemetry_zero_vs_nonzero_control_and_real_prove_metrics() {
    let src = "pub fn echo(x: i64) -> i64 { return x; }\npub fn main() -> i32 { return 0; }\n";
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "ctrl.zil", src);
    let mut session = CompilationSession::new();

    // 1. Ordinary Layer-1 check must observe 0 prover calls and 0 external solver invocations
    //    via the live thread-local telemetry scope (not a hardcoded constant).
    let check_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let check_rep = session.compile_source_with_observer(&unit, &check_opts, &mut |_| {});
    assert_eq!(check_rep.status, ResultCategory::Success);
    assert_eq!(check_rep.verification_runs, 1);
    assert_eq!(check_rep.prover_calls, 0);
    assert_eq!(check_rep.external_solver_invocations, 0);

    // 2. Nonzero control: invoking the exact same telemetry hooks inside an observer during
    //    `compile_source_with_observer` MUST surface directly on `CompileReport`!
    let ctrl_rep = session.compile_source_with_observer(&unit, &check_opts, &mut |ev| {
        if ev.phase == Phase::Parse {
            zil_base::telemetry::record_prover_call();
            zil_base::telemetry::record_external_solver_invocation();
            zil_base::telemetry::record_external_solver_invocation();
        }
    });
    assert_eq!(ctrl_rep.status, ResultCategory::Success);
    assert_eq!(
        ctrl_rep.prover_calls, 1,
        "CompileReport.prover_calls must reflect live call-site telemetry, not a hardcoded 0"
    );
    assert_eq!(
        ctrl_rep.external_solver_invocations, 2,
        "CompileReport.external_solver_invocations must reflect live call-site telemetry, not a hardcoded 0"
    );

    // 3. Real Layer-2 `prove_source` control (when compiled with `--features formal`):
    //    must report nonzero prover_calls, nonzero external_solver_invocations,
    //    `verifier_adapter_loc == None`, and exact real SMT line counts separate from steps.
    #[cfg(feature = "formal")]
    {
        let sidecar = "#spec echo {\n    ensures result == x\n}\n";
        let mut prove_opts = zil_driver::ProveCliOptions::default();
        prove_opts.prove.level = zil_prove::VerificationLevel::Smt;
        prove_opts.prove.solver = zil_prove::SmtSolver::Cvc5;
        prove_opts.prove.strict = true;
        let rep = zil_driver::prove_source("ctrl", src, Some(sidecar), &prove_opts);
        let proved = rep.proved.as_ref().expect("proved module");
        assert_eq!(rep.verdict(), Some(zil_prove::ProveVerdict::Proved));
        assert_eq!(rep.verification_runs, 1);
        assert!(
            rep.prover_calls >= 1,
            "expected >= 1 real prover_calls, got {}",
            rep.prover_calls
        );
        assert!(
            rep.external_solver_invocations >= 1,
            "expected >= 1 real external_solver_invocations, got {}",
            rep.external_solver_invocations
        );
        assert_eq!(
            proved.metrics.verifier_adapter_loc, None,
            "verifier_adapter_loc must not be hardcoded to 0 at runtime"
        );
        assert!(proved.metrics.generated_vc_count >= 1);
        assert!(proved.metrics.generated_smt_lines > 0);
        assert_eq!(
            proved.metrics.auto_generated_proof_loc,
            proved.metrics.generated_smt_lines + proved.metrics.exported_lean_lines
        );
        assert!(proved.metrics.alethe_proof_steps > 0);
        let json = proved.trust_ledger.to_json_with_telemetry(
            &proved.metrics,
            proved.level,
            proved.strict,
            Some(rep.verification_runs),
            Some(zil_base::telemetry::InvocationCounts {
                prover_calls: rep.prover_calls,
                external_solver_invocations: rep.external_solver_invocations,
            }),
        );
        assert!(json.contains("\"verifier_adapter_loc\":null"), "{json}");
        assert!(json.contains("\"verification_runs\":1"), "{json}");
        assert!(
            json.contains(&format!("\"prover_calls\":{}", rep.prover_calls)),
            "{json}"
        );
        assert!(
            json.contains(&format!(
                "\"external_solver_invocations\":{}",
                rep.external_solver_invocations
            )),
            "{json}"
        );
    }
}
