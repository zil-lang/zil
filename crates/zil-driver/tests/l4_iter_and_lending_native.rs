//! End-to-end dual-backend native execution, std.iter / LendingIterator closure,
//! safety rejection, and Raw/Wire independent `zil-check` verifier tests for
//! Batch L4-2 (G9.3).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, Phase, ResultCategory, Span};
use zil_check::{CheckBudget, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{
    BinOp, Block, BlockId, Body, Callee, Certificate, ConstValue, FnId, FnRole, FnSig, Function,
    FunctionCertificate, Instruction, InstructionKind, IntTy, IntrinsicOp, Local, LocalDecl,
    Module, Mutability, OpaqueTy, Operand, ParamEnv, Place, Projection, Region, ResumeMode, Rvalue,
    Terminator, TyKind, TyTable, decode_certificate, decode_module, encode_certificate,
    encode_module,
};
use zil_solve::{Budget as SolveBudget, solve_module};

fn sp() -> Span {
    Span::new(FileId(0), 0, 0)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-l4-2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> (i32, String) {
    let mut expected: Option<(i32, String)> = None;
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}) for {}: {}",
            entry.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if let Some((prev_code, ref prev_stdout)) = expected {
            assert_eq!(code, prev_code, "exit mismatch on {label}");
            assert_eq!(&stdout, prev_stdout, "stdout mismatch on {label}");
        } else {
            expected = Some((code, stdout));
        }
    }
    expected.expect("at least one backend ran")
}

#[test]
fn l4_2_iterator_refill_and_string_search_native() {
    let root = repo_root().join("tests/language-readiness/terminal/library-and-ui");
    let cases = [
        ("iterator", root.join("iterator.zil")),
        (
            "callable_store_field_refill",
            root.join("growing-hash-collections/callable-store-field-refill.zil"),
        ),
        ("string_search", root.join("string_search.zil")),
        ("store_element_field", root.join("store_element_field.zil")),
    ];

    for (name, path) in cases {
        let dir = temp_dir(name);
        let (code, _stdout) = build_and_run_dual(&dir, &path);
        assert_eq!(code, 0, "expected exit 0 for {}", path.display());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn l4_2_owning_iter_pipeline_and_lending_iterator_native() {
    let root = repo_root().join("tests/language-readiness/iterator-adapters");
    let cases = [
        ("owning_pipeline", root.join("owning-pipeline.zil")),
        ("owned_fold", root.join("owned-fold.zil")),
        ("borrowed_consumer", root.join("borrowed-consumer.zil")),
    ];

    for (name, path) in cases {
        let dir = temp_dir(name);
        let (code, _stdout) = build_and_run_dual(&dir, &path);
        assert_eq!(code, 0, "expected exit 0 for {}", path.display());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn l4_2_safety_negative_store_borrow_and_iterator_capture_reset() {
    let root = repo_root().join("tests/language-readiness/terminal/library-and-ui");

    // 1. store_element_field_conflict.zil must be strictly rejected at Phase::Analyze
    //    with E-SAFETY-SOLVE and LoanConflict.
    {
        let entry = root.join("store_element_field_conflict.zil");
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "expected SafeReject for {}: {:?}",
            entry.display(),
            report.diagnostics
        );
        assert!(
            report.diagnostics.iter().any(|d| d.phase == Phase::Analyze
                && d.code == "E-SAFETY-SOLVE"
                && d.message.contains("LoanConflict")),
            "expected Phase::Analyze E-SAFETY-SOLVE LoanConflict for {}, got: {:?}",
            entry.display(),
            report.diagnostics
        );
    }

    // 2. iterator_capture_reset_invalid.zil must be strictly rejected at Phase::Analyze
    //    with E-SAFETY-SOLVE.
    {
        let entry = root.join("iterator_capture_reset_invalid.zil");
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "expected SafeReject for {}: {:?}",
            entry.display(),
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.phase == Phase::Analyze && d.code == "E-SAFETY-SOLVE"),
            "expected Phase::Analyze E-SAFETY-SOLVE for {}, got: {:?}",
            entry.display(),
            report.diagnostics
        );
    }
}

/// Builds a Raw/Wire module with two genuinely independent locally-created
/// `Vec<i64>` owners (`VecNew`), borrowed concurrently (`Shared` + `Exclusive` `VecBorrow`).
/// Because both owners are distinct locals, they are disjoint and MUST be accepted by both
/// Solver and `zil-check`. If `same_vec == true`, both borrows target `Local(0)` and MUST be
/// rejected with `ViolationKind::LoanConflict`.
fn build_vec_borrow_module(same_vec: bool, exclusive_first: bool) -> Module {
    let mut tys = TyTable::new();
    let i64_ty = tys.intern(TyKind::Int(IntTy::I64));
    let vec_ty = tys.intern(TyKind::Opaque(OpaqueTy::Vec { element: i64_ty }));
    let vec_shared = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: vec_ty,
    });
    let vec_excl = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: vec_ty,
    });
    let shared_ref = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: i64_ty,
    });
    let excl_ref = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: i64_ty,
    });

    let (first_mut, second_mut, first_vec_ref, second_vec_ref, first_ty, second_ty) =
        if exclusive_first {
            (
                Mutability::Exclusive,
                Mutability::Shared,
                vec_excl,
                vec_shared,
                excl_ref,
                shared_ref,
            )
        } else {
            (
                Mutability::Shared,
                Mutability::Exclusive,
                vec_shared,
                vec_excl,
                shared_ref,
                excl_ref,
            )
        };
    let second_owner = if same_vec { Local(0) } else { Local(1) };

    let body = Body {
        locals: vec![
            LocalDecl {
                ty: vec_ty,
                name: None,
            },
            LocalDecl {
                ty: vec_ty,
                name: None,
            },
            LocalDecl {
                ty: first_vec_ref,
                name: None,
            },
            LocalDecl {
                ty: second_vec_ref,
                name: None,
            },
            LocalDecl {
                ty: first_ty,
                name: None,
            },
            LocalDecl {
                ty: second_ty,
                name: None,
            },
            LocalDecl {
                ty: i64_ty,
                name: None,
            },
            LocalDecl {
                ty: i64_ty,
                name: None,
            },
            LocalDecl {
                ty: i64_ty,
                name: None,
            },
        ],
        param_count: 0,
        result: i64_ty,
        captures: Vec::new(),
        closure: None,
        drop_flags: Vec::new(),
        param_env: ParamEnv::default(),
        blocks: vec![
            Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::StorageLive(Local(0)),
                    span: sp(),
                }],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecNew),
                    args: Vec::new(),
                    dest: Place::local(Local(0)),
                    target: BlockId(1),
                    cancel: None,
                },
                terminator_span: sp(),
            },
            Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::StorageLive(Local(1)),
                    span: sp(),
                }],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecNew),
                    args: Vec::new(),
                    dest: Place::local(Local(1)),
                    target: BlockId(2),
                    cancel: None,
                },
                terminator_span: sp(),
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(2)),
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(2)),
                            value: Rvalue::Ref {
                                region: Region::Static,
                                mutability: first_mut,
                                place: Place::local(Local(0)),
                            },
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(4)),
                        span: sp(),
                    },
                ],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecBorrow {
                        mutability: first_mut,
                    }),
                    args: vec![
                        if first_mut == Mutability::Exclusive {
                            Operand::Move(Place::local(Local(2)))
                        } else {
                            Operand::Copy(Place::local(Local(2)))
                        },
                        Operand::Const(ConstValue::Int {
                            ty: IntTy::I64,
                            bits: 0,
                        }),
                    ],
                    dest: Place::local(Local(4)),
                    target: BlockId(3),
                    cancel: None,
                },
                terminator_span: sp(),
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(3)),
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(3)),
                            value: Rvalue::Ref {
                                region: Region::Static,
                                mutability: second_mut,
                                place: Place::local(second_owner),
                            },
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(5)),
                        span: sp(),
                    },
                ],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecBorrow {
                        mutability: second_mut,
                    }),
                    args: vec![
                        if second_mut == Mutability::Exclusive {
                            Operand::Move(Place::local(Local(3)))
                        } else {
                            Operand::Copy(Place::local(Local(3)))
                        },
                        Operand::Const(ConstValue::Int {
                            ty: IntTy::I64,
                            bits: 0,
                        }),
                    ],
                    dest: Place::local(Local(5)),
                    target: BlockId(4),
                    cancel: None,
                },
                terminator_span: sp(),
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(6)),
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(6)),
                            value: Rvalue::Use(Operand::Copy(
                                Place::local(Local(4)).project(Projection::Deref),
                            )),
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(7)),
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(7)),
                            value: Rvalue::Use(Operand::Copy(
                                Place::local(Local(5)).project(Projection::Deref),
                            )),
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(8)),
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(8)),
                            value: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Copy(Place::local(Local(6))),
                                rhs: Operand::Copy(Place::local(Local(7))),
                            },
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(1)),
                        },
                        span: sp(),
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(0)),
                        },
                        span: sp(),
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(8))),
                },
                terminator_span: sp(),
            },
        ],
    };

    Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![Function {
            name: "vec_borrow_case".into(),
            sig: FnSig {
                type_params: 0,
                region_params: 0,
                params: Vec::new(),
                result: i64_ty,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body,
        }],
        foreigns: Vec::new(),
        dyn_impls: Vec::new(),
        statics: Vec::new(),
    }
}

#[test]
fn raw_wire_vec_borrow_conflict_rejected_and_disjoint_accepted_by_zil_check() {
    let forged = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let forged_bytes = encode_certificate(&forged);

    for (label, m) in [
        (
            "same_vec_excl_then_shared",
            build_vec_borrow_module(true, true),
        ),
        (
            "same_vec_shared_then_excl",
            build_vec_borrow_module(true, false),
        ),
    ] {
        let solve_err = solve_module(&m, SolveBudget { steps: 200_000 }).expect_err(&format!(
            "{label}: solver must reject overlapping Vec borrows"
        ));
        assert!(
            format!("{solve_err:?}").contains("LoanConflict"),
            "{label}: expected LoanConflict, got {solve_err:?}"
        );
        check_module(m.clone(), &forged, CheckBudget { steps: 200_000 })
            .expect_err(&format!("{label}: zil-check must reject raw forged cert"));
        let wire_mod = decode_module(&encode_module(&m)).expect("wire decode");
        let wire_cert = decode_certificate(&forged_bytes).expect("cert decode");
        check_module(wire_mod, &wire_cert, CheckBudget { steps: 200_000 })
            .expect_err(&format!("{label}: zil-check must reject wire forged cert"));
    }

    for (label, m) in [
        (
            "disjoint_vecs_excl_then_shared",
            build_vec_borrow_module(false, true),
        ),
        (
            "disjoint_vecs_shared_then_excl",
            build_vec_borrow_module(false, false),
        ),
    ] {
        let cert = solve_module(&m, SolveBudget { steps: 200_000 })
            .unwrap_or_else(|e| panic!("{label}: solver must accept disjoint Vecs, got {e:?}"));
        check_module(m.clone(), &cert, CheckBudget { steps: 200_000 }).unwrap_or_else(|e| {
            panic!("{label}: zil-check must accept raw disjoint Vecs, got {e:?}")
        });
        let wire_mod = decode_module(&encode_module(&m)).expect("wire decode");
        let wire_cert = decode_certificate(&encode_certificate(&cert)).expect("cert decode");
        check_module(wire_mod, &wire_cert, CheckBudget { steps: 200_000 }).unwrap_or_else(|e| {
            panic!("{label}: zil-check must accept wire disjoint Vecs, got {e:?}")
        });
    }
}

#[test]
fn source_same_vec_borrow_rejected_and_distinct_owners_native() {
    let dir = temp_dir("vec_borrow_aliasing");
    let bad = dir.join("bad_alias.zil");
    std::fs::write(
        &bad,
        r#"
fn main() -> i32 {
    var a: Vec<i64> = Vec.new();
    a.push(10);
    let r = a.at(0);
    let m = a.at_mut(0);
    m.* = 20;
    if r.* + m.* == 40 { return 0; }
    return 1;
}
"#,
    )
    .expect("write bad");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &bad,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(report.status, ResultCategory::SafeReject);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.phase == Phase::Analyze && d.code == "E-SAFETY-SOLVE"),
        "expected E-SAFETY-SOLVE, got {:?}",
        report.diagnostics
    );

    let good = dir.join("good_distinct.zil");
    std::fs::write(
        &good,
        r#"
fn main() -> i32 {
    var a: Vec<i64> = Vec.new();
    var b: Vec<i64> = Vec.new();
    a.push(10);
    b.push(20);
    let r = a.at(0);
    let m = b.at_mut(0);
    m.* = 30;
    if r.* + m.* == 40 { return 0; }
    return 1;
}
"#,
    )
    .expect("write good");
    let (code, _) = build_and_run_dual(&dir, &good);
    assert_eq!(code, 0);
    let _ = std::fs::remove_dir_all(&dir);
}
