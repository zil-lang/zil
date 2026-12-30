#![allow(unused_imports)]
//! Path-sensitive CFG provenance closure & Raw/Wire counterexample tests
//! addressing Round 9 review findings on PR #103 (G8.6 Task worker provenance),
//! PR #104 (G8.5 OwnedDyn-erased MutexGuard transfer), and PR #105 (G7.2 ScopedCallback
//! foreign provider provenance & Raw/Wire same-root alias conflict).

use zil_base::{FileId, Span};
use zil_check::{CheckBudget, CheckError, CheckErrorKind, Violation, ViolationKind, check_module};
use zil_ir::body::{
    AdtDef, AdtKind, ArgsId, Block, BlockId, Body, Callee, Certificate, ClosureDef, ClosureId,
    ClosureKind, ConstValue, DynDef, DynId, DynImpl, DynSlotSig, FieldDef, FnId, FnRole, FnSig,
    ForeignAbi, ForeignCallbackRole, ForeignDecl, ForeignId, Function, FunctionCertificate,
    GenericArgs, Instruction, InstructionKind, IntTy, IntrinsicOp, Local, LocalDecl, Module,
    Mutability, OpaqueTy, Operand, ParamEnv, Place, PlaceRoot, Projection, Region, ResumeMode,
    Rvalue, Terminator, TyKind, TyTable, VariantDef, decode_module, encode_module,
};
use zil_solve::{Budget, SolveError};

fn sp() -> Span {
    Span::new(FileId(0), 0, 0)
}

fn verify_wire_roundtrip(module: &Module) -> Result<(), CheckError> {
    let bytes = encode_module(module);
    let decoded = decode_module(&bytes).expect("wire roundtrip must decode");
    let cert = zil_solve::solve_module(&decoded, Budget { steps: 200_000 }).unwrap_or_else(|_| {
        Certificate {
            functions: (0..decoded.functions.len())
                .map(|i| FunctionCertificate {
                    function: FnId::from_index(i),
                    invariants: Vec::new(),
                    arith_certs: Vec::new(),
                })
                .collect(),
        }
    });
    check_module(decoded, &cert, CheckBudget { steps: 200_000 }).map(|_| ())
}

fn assert_rejected_with(res: Result<(), CheckError>, needle: &str) {
    match res {
        Err(error) => match error.kind {
            CheckErrorKind::CertificateShape(msg) => {
                assert!(
                    msg.contains(needle),
                    "expected error containing `{needle}`, got `{msg}`"
                );
            }
            other => panic!("expected CertificateShape containing `{needle}`, got {other:?}"),
        },
        Ok(()) => panic!("expected rejection containing `{needle}`, but module was accepted"),
    }
}

fn build_scoped_provider_module(mode: &str) -> Module {
    let mut tys = TyTable::new();
    let unit = tys.intern(TyKind::Unit);
    let bool_ty = tys.intern(TyKind::Bool);
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let i64_ty = tys.intern(TyKind::Int(IntTy::I64));
    let handle = tys.intern(TyKind::Opaque(OpaqueTy::ForeignHandle));
    let cb_ty = tys.intern(TyKind::Opaque(OpaqueTy::ForeignCallback {
        params: vec![handle, i32_ty],
        result: i64_ty,
    }));
    let reg_ty = tys.intern(TyKind::Opaque(OpaqueTy::ForeignCallback {
        params: vec![cb_ty, handle],
        result: handle,
    }));
    let close_ty = tys.intern(TyKind::Opaque(OpaqueTy::ForeignCallback {
        params: vec![handle],
        result: unit,
    }));
    let f_fn_ty = tys.intern(TyKind::FnPtr {
        params: vec![i32_ty],
        result: i32_ty,
    });
    let f_mut_ref = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: f_fn_ty,
    });
    let f_shared_ref = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: f_fn_ty,
    });
    let body_fn_ty = tys.intern(TyKind::FnPtr {
        params: Vec::new(),
        result: i32_ty,
    });
    let out_ty = tys.intern(TyKind::Tuple(vec![bool_ty, i32_ty]));

    let f_body = Body {
        param_count: 1,
        locals: vec![LocalDecl {
            ty: i32_ty,
            name: None,
        }],
        captures: Vec::new(),
        closure: None,
        result: i32_ty,
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![Block {
            instructions: Vec::new(),
            terminator: Terminator::Return {
                value: Operand::Copy(Place::local(Local(0))),
            },
            terminator_span: sp(),
        }],
    };
    let b_body = Body {
        param_count: 0,
        locals: Vec::new(),
        captures: Vec::new(),
        closure: None,
        result: i32_ty,
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![Block {
            instructions: Vec::new(),
            terminator: Terminator::Return {
                value: Operand::Const(ConstValue::Int {
                    ty: IntTy::I32,
                    bits: 0,
                }),
            },
            terminator_span: sp(),
        }],
    };

    let main_body = match mode {
        "branch_join" => Body {
            param_count: 1,
            locals: vec![
                LocalDecl {
                    ty: bool_ty,
                    name: None,
                },
                LocalDecl {
                    ty: reg_ty,
                    name: None,
                },
                LocalDecl {
                    ty: close_ty,
                    name: None,
                },
                LocalDecl {
                    ty: f_fn_ty,
                    name: None,
                },
                LocalDecl {
                    ty: f_mut_ref,
                    name: None,
                },
                LocalDecl {
                    ty: body_fn_ty,
                    name: None,
                },
                LocalDecl {
                    ty: out_ty,
                    name: None,
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: i32_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::StorageLive(Local(1)),
                        span: sp(),
                    }],
                    terminator: Terminator::Switch {
                        discr: Operand::Copy(Place::local(Local(0))),
                        arms: vec![(0, BlockId(1))],
                        otherwise: BlockId(2),
                    },
                    terminator_span: sp(),
                },
                // bb1: unproved_reg (ForeignId(2))
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::ForeignFnRef(ForeignId(2)),
                        },
                        span: sp(),
                    }],
                    terminator: Terminator::Goto { target: BlockId(3) },
                    terminator_span: sp(),
                },
                // bb2: good_reg (ForeignId(0)) — later in block order!
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::ForeignFnRef(ForeignId(0)),
                        },
                        span: sp(),
                    }],
                    terminator: Terminator::Goto { target: BlockId(3) },
                    terminator_span: sp(),
                },
                // bb3: join -> ScopedCallback(Local(1), good_close, &mut f, body)
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(2)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(2)),
                                value: Rvalue::ForeignFnRef(ForeignId(1)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(3)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(3)),
                                value: Rvalue::FnRef(FnId(0)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(4)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(4)),
                                value: Rvalue::Ref {
                                    region: Region::Static,
                                    mutability: Mutability::Exclusive,
                                    place: Place::local(Local(3)),
                                },
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(5)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(5)),
                                value: Rvalue::FnRef(FnId(1)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(6)),
                            span: sp(),
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopedCallback),
                        args: vec![
                            Operand::Copy(Place::local(Local(1))),
                            Operand::Copy(Place::local(Local(2))),
                            Operand::Copy(Place::local(Local(4))),
                            Operand::Copy(Place::local(Local(5))),
                        ],
                        dest: Place::local(Local(6)),
                        target: BlockId(4),
                        cancel: None,
                    },
                    terminator_span: sp(),
                },
                Block {
                    instructions: Vec::new(),
                    terminator: Terminator::Return {
                        value: Operand::Const(ConstValue::Int {
                            ty: IntTy::I32,
                            bits: 0,
                        }),
                    },
                    terminator_span: sp(),
                },
            ],
        },
        "reassign_after_call" => Body {
            param_count: 1,
            locals: vec![
                LocalDecl {
                    ty: bool_ty,
                    name: None,
                },
                LocalDecl {
                    ty: reg_ty,
                    name: None,
                },
                LocalDecl {
                    ty: close_ty,
                    name: None,
                },
                LocalDecl {
                    ty: f_fn_ty,
                    name: None,
                },
                LocalDecl {
                    ty: f_mut_ref,
                    name: None,
                },
                LocalDecl {
                    ty: body_fn_ty,
                    name: None,
                },
                LocalDecl {
                    ty: out_ty,
                    name: None,
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: i32_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(1)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(1)),
                                value: Rvalue::ForeignFnRef(ForeignId(2)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(2)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(2)),
                                value: Rvalue::ForeignFnRef(ForeignId(1)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(3)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(3)),
                                value: Rvalue::FnRef(FnId(0)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(4)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(4)),
                                value: Rvalue::Ref {
                                    region: Region::Static,
                                    mutability: Mutability::Exclusive,
                                    place: Place::local(Local(3)),
                                },
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(5)),
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(5)),
                                value: Rvalue::FnRef(FnId(1)),
                            },
                            span: sp(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(6)),
                            span: sp(),
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopedCallback),
                        args: vec![
                            Operand::Copy(Place::local(Local(1))),
                            Operand::Copy(Place::local(Local(2))),
                            Operand::Copy(Place::local(Local(4))),
                            Operand::Copy(Place::local(Local(5))),
                        ],
                        dest: Place::local(Local(6)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: sp(),
                },
                // bb1: overwrite Local(1) with good_reg AFTER ScopedCallback!
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::ForeignFnRef(ForeignId(0)),
                        },
                        span: sp(),
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Const(ConstValue::Int {
                            ty: IntTy::I32,
                            bits: 0,
                        }),
                    },
                    terminator_span: sp(),
                },
            ],
        },
        "same_root_alias" | "disjoint_alias_control" => {
            // Identical call & lifetime structure; the only difference is whether
            // shared borrow `Local(4)` borrows the same root `Local(3)` as the
            // exclusive `&mut Local(3)` published to `ScopedCallback`, or a
            // provably disjoint local `Local(9)`.
            let shared_target = if mode == "same_root_alias" {
                Local(3)
            } else {
                Local(9)
            };
            Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: bool_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: reg_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: close_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: f_fn_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: f_shared_ref,
                        name: None,
                    },
                    LocalDecl {
                        ty: f_mut_ref,
                        name: None,
                    },
                    LocalDecl {
                        ty: body_fn_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: out_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: f_fn_ty,
                        name: None,
                    },
                    LocalDecl {
                        ty: f_fn_ty,
                        name: None,
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: i32_ty,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![
                    Block {
                        instructions: vec![
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(1)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(1)),
                                    value: Rvalue::ForeignFnRef(ForeignId(0)),
                                },
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(2)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(2)),
                                    value: Rvalue::ForeignFnRef(ForeignId(1)),
                                },
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(3)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(3)),
                                    value: Rvalue::FnRef(FnId(0)),
                                },
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(9)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(9)),
                                    value: Rvalue::FnRef(FnId(0)),
                                },
                                span: sp(),
                            },
                            // Create shared borrow Local(4) = &shared_target
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(4)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(4)),
                                    value: Rvalue::Ref {
                                        region: Region::Static,
                                        mutability: Mutability::Shared,
                                        place: Place::local(shared_target),
                                    },
                                },
                                span: sp(),
                            },
                            // Create exclusive borrow Local(5) = &mut Local(3) while Local(4) is live
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(5)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(5)),
                                    value: Rvalue::Ref {
                                        region: Region::Static,
                                        mutability: Mutability::Exclusive,
                                        place: Place::local(Local(3)),
                                    },
                                },
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(6)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(6)),
                                    value: Rvalue::FnRef(FnId(1)),
                                },
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(7)),
                                span: sp(),
                            },
                        ],
                        terminator: Terminator::Call {
                            callee: Callee::Intrinsic(IntrinsicOp::ScopedCallback),
                            args: vec![
                                Operand::Copy(Place::local(Local(1))),
                                Operand::Copy(Place::local(Local(2))),
                                Operand::Move(Place::local(Local(5))),
                                Operand::Copy(Place::local(Local(6))),
                            ],
                            dest: Place::local(Local(7)),
                            target: BlockId(1),
                            cancel: None,
                        },
                        terminator_span: sp(),
                    },
                    // bb1: read through shared alias Local(4) AFTER exclusive publication!
                    Block {
                        instructions: vec![
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(8)),
                                span: sp(),
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(8)),
                                    value: Rvalue::Use(Operand::Copy(Place {
                                        root: PlaceRoot::Local(Local(4)),
                                        projections: vec![Projection::Deref],
                                    })),
                                },
                                span: sp(),
                            },
                        ],
                        terminator: Terminator::Return {
                            value: Operand::Const(ConstValue::Int {
                                ty: IntTy::I32,
                                bits: 0,
                            }),
                        },
                        terminator_span: sp(),
                    },
                ],
            }
        }
        other => unreachable!("unknown mode {other}"),
    };

    Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![
            Function {
                name: "cb_fn".into(),
                sig: FnSig {
                    type_params: 0,
                    region_params: 0,
                    params: vec![i32_ty],
                    result: i32_ty,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body: f_body,
            },
            Function {
                name: "body_fn".into(),
                sig: FnSig {
                    type_params: 0,
                    region_params: 0,
                    params: Vec::new(),
                    result: i32_ty,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body: b_body,
            },
            Function {
                name: "main".into(),
                sig: FnSig {
                    type_params: 0,
                    region_params: 0,
                    params: vec![bool_ty],
                    result: i32_ty,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body: main_body,
            },
        ],
        foreigns: vec![
            ForeignDecl {
                symbol: "good_reg".into(),
                abi: ForeignAbi::C,
                params: vec![cb_ty, handle],
                result: handle,
                noescape_params: Vec::new(),
                callback_role: Some(ForeignCallbackRole::ScopedRegister),
                thread_async_driver_transfer: false,
            },
            ForeignDecl {
                symbol: "good_close".into(),
                abi: ForeignAbi::C,
                params: vec![handle],
                result: unit,
                noescape_params: Vec::new(),
                callback_role: Some(ForeignCallbackRole::ScopedClose),
                thread_async_driver_transfer: false,
            },
            ForeignDecl {
                symbol: "unproved_reg".into(),
                abi: ForeignAbi::C,
                params: vec![handle],
                result: unit,
                noescape_params: Vec::new(),
                callback_role: None,
                thread_async_driver_transfer: false,
            },
        ],
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    }
}

#[test]
fn raw_wire_scoped_provider_branch_join_must_fail_closed() {
    let module = build_scoped_provider_module("branch_join");
    assert_rejected_with(verify_wire_roundtrip(&module), "path-unique");
}

#[test]
fn raw_wire_scoped_provider_reassignment_after_call_must_fail_closed() {
    let module = build_scoped_provider_module("reassign_after_call");
    assert_rejected_with(verify_wire_roundtrip(&module), "signature mismatch");
}

#[test]
fn raw_wire_scoped_callback_same_root_alias_conflict_is_rejected_by_checker() {
    // 1. Disjoint control: identical ScopedCallback call & bb0->bb1 lifetime shape,
    //    but shared borrow Local(4) = &Local(9) is provably disjoint from exclusive
    //    borrow Local(5) = &mut Local(3). Both Solver and Verify MUST accept.
    let disjoint_module = build_scoped_provider_module("disjoint_alias_control");
    let disjoint_bytes = encode_module(&disjoint_module);
    let disjoint_decoded = decode_module(&disjoint_bytes).expect("disjoint wire decode");
    let disjoint_cert = zil_solve::solve_module(&disjoint_decoded, Budget { steps: 200_000 })
        .expect("disjoint alias control must solve without violation");
    assert_eq!(
        disjoint_cert.functions.len(),
        3,
        "disjoint control certificate must cover all 3 functions"
    );
    check_module(
        disjoint_decoded.clone(),
        &disjoint_cert,
        CheckBudget { steps: 200_000 },
    )
    .expect("zil-check must accept disjoint alias control with solved certificate");

    // Also prove that a structurally complete 3-function certificate (no missing
    // function certificates, matching the join-free bb0->bb1 CFG) is accepted by
    // zil-check on the disjoint control — so rejection below cannot be caused by
    // CertificateShape("one function certificate per function").
    let structural_cert = Certificate {
        functions: (0..3)
            .map(|i| FunctionCertificate {
                function: FnId::from_index(i),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            })
            .collect(),
    };
    check_module(
        disjoint_decoded,
        &structural_cert,
        CheckBudget { steps: 200_000 },
    )
    .expect("zil-check must accept disjoint alias control with structurally complete certificate");

    // 2. Same-root alias conflict: identical module, changing ONLY Local(4)'s
    //    borrowed target from Local(9) to Local(3) (same root as `&mut Local(3)`).
    let conflict_module = build_scoped_provider_module("same_root_alias");
    let conflict_bytes = encode_module(&conflict_module);
    let conflict_decoded = decode_module(&conflict_bytes).expect("conflict wire decode");

    // 2a. Solver must reject specifically with ViolationKind::LoanConflict on Local(3) in FnId(2).
    let solve_errors = zil_solve::solve_module(&conflict_decoded, Budget { steps: 200_000 })
        .expect_err("solver must reject live shared alias across exclusive &mut f publication");
    assert!(
        solve_errors.iter().any(|err| matches!(
            err,
            SolveError::Violation {
                function,
                violation: Violation {
                    kind: ViolationKind::LoanConflict { place, .. },
                    ..
                },
            } if *function == FnId(2) && *place == Place::local(Local(3))
        )),
        "expected Solver SolveError::Violation(LoanConflict on Local(3) in FnId(2)), got: {solve_errors:?}"
    );

    // 2b. Verify must independently reject with CheckErrorKind::Violation(LoanConflict on Local(3))
    //     when given a structurally valid 3-function certificate (both `structural_cert` and the
    //     certificate solved from the isomorphic disjoint control).
    for (label, cert) in [
        ("structural_cert", &structural_cert),
        ("disjoint_solved_cert", &disjoint_cert),
    ] {
        let check_err = check_module(
            conflict_decoded.clone(),
            cert,
            CheckBudget { steps: 200_000 },
        )
        .expect_err("zil-check must independently reject same-root alias conflict");
        assert_eq!(
            check_err.function,
            FnId(2),
            "expected rejection in FnId(2) with {label}, got {check_err:?}"
        );
        assert!(
            matches!(
                check_err.kind,
                CheckErrorKind::Violation(Violation {
                    kind: ViolationKind::LoanConflict { ref place, .. },
                    ..
                }) if *place == Place::local(Local(3))
            ),
            "expected zil-check Violation(LoanConflict on Local(3)) with {label}, got: {check_err:?}"
        );
    }
}
