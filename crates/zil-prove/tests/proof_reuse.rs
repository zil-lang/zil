//! Comprehensive S7 Incremental Proof Reuse Integration & Soundness Test Suite.
//!
//! Exercises REAL `z3`, REAL `cvc5 --produce-proofs --proof-format-mode=alethe`,
//! REAL `lean` (4.37.1), REAL `zil_syntax::parse`, and REAL `zil_check::check_module`
//! (`VerifiedModule`) across all 11 S7 acceptance gates:
//!
//! 1. Independent targets + provider/consumer private `#proof` edit cutoff + cold/warm parity
//! 2. Editing an unfolded `#model` body invalidates dependent goals (and catches regressions)
//! 3. Deleting/revoking a `#lemma` invalidates dependent goals & counts `revoked_obligations`
//! 4. Strengthening `requires` / assumptions invalidates & rejects vacuous preconditions
//! 5. Changing `stable` scope invalidates & triggers domain stability rejection
//! 6. Adding a new domain writer OR changing a `dyn` impl invalidates affected goals while untouched goals replay
//! 7. Toggling `--strict` rejects `SmtTrusted` (`vc_strict_trust_rejections >= 1`) + tampered `AletheProof` triggers `vc_replay_rejections >= 1` and falls back to fresh `cvc5`
//! 8. Cross-process wire replay (`CrossProcessReplayCache`) replays `AletheProof`, refuses `SmtTrusted`, forces live `SAT(H)`, and rejects corrupted blobs
//! 9. Target `pointer_width: 64 -> 32` invalidates cached proofs and enforces exact 32-bit `usize` bounds & shift width
//! 10. Real Lean 4.37.1 L4 receipt replay, invalidation on theorem/`#model` edits, and disk tamper rejection (`lean_replay_rejections >= 1`)
//! 11. Failed, vacuous, and uncovered obligations are NEVER cached and are tracked accurately (`vc_uncovered`)

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, ModuleId, SourceUnit, Span};
use zil_check::{CheckBudget, VerifiedModule, check_module};
use zil_ir::body::{
    AdtDef, AdtKind, BinOp, Block, BlockId, Body, Callee, Certificate, ConstValue, DynDef, DynImpl,
    DynSlotSig, FieldDef, FieldIdx, FieldRef, FnId, FnRole, FnSig, Function, FunctionCertificate,
    GenericArgs, Instruction, InstructionKind, IntTy, IntrinsicOp, Local, LocalDecl,
    Module as IrModule, Mutability, Operand, ParamEnv, Place, PlaceRoot, Projection, Region,
    ResumeMode, Rvalue, ScopeAccessContract, ScopeAddr, StateContractClause, Terminator, TyId,
    TyKind, TyTable, VariantDef, VariantIdx,
};
use zil_prove::{
    CachedProofArtifact, ComparatorError, CrossProcessReplayCache, ObligationStatus, ProofOrigin,
    ProofReuseCache, ProofReuseStats, ProofWireError, ProveOptions, ProveVerdict,
    SessionProofCache, SmtSolver, VerificationLevel, decode_replayable_artifact,
    encode_replayable_artifact, export_lean_module, lean_cache_key, live_lean_version,
    live_solver_version, prove_module_with_cache, resolve_lean_binary,
    run_lean_verifier_with_cache, smt_wrap_int_for_width,
};

fn dummy_span() -> Span {
    Span::new(FileId(1), 0, 0)
}

fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil_s7_reuse_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn verify_ir(ir: IrModule) -> VerifiedModule {
    let cert = Certificate {
        functions: (0..ir.functions.len())
            .map(|i| FunctionCertificate {
                function: FnId::from_index(i),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            })
            .collect(),
    };
    check_module(ir, &cert, CheckBudget { steps: 1_000_000 })
        .expect("test IR module passes zil-check")
}

fn parse_zil(src: &str) -> zil_syntax::ast::Module {
    let su = SourceUnit::new(FileId(1), ModuleId(1), "test.zil", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.is_ok(), "ZIL parse failed: {:?}", parsed.diagnostics);
    parsed.module
}

fn strict_cvc5_opts() -> ProveOptions {
    ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        pointer_width: 64,
        ..ProveOptions::default()
    }
}

/// Builds a straight-line checked `fn <name>(<param>: i64) -> i64 { <param> + <delta> }`.
fn mk_add_const_i64_fn(name: &str, param: &str, delta: i64, ty_i64: TyId) -> Function {
    let sp = dummy_span();
    Function {
        name: name.to_owned(),
        sig: FnSig {
            params: vec![ty_i64],
            result: ty_i64,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 1,
            locals: vec![
                LocalDecl {
                    ty: ty_i64,
                    name: Some(param.to_owned()),
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("out".to_owned()),
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: ty_i64,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(1)),
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Copy(Place::local(Local(0))),
                                rhs: Operand::Const(ConstValue::Int {
                                    ty: IntTy::I64,
                                    bits: delta as u128,
                                }),
                            },
                        },
                        span: sp,
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(1))),
                },
                terminator_span: sp,
            }],
        },
    }
}

/// Builds a straight-line `fn <name>(x: usize) -> usize { x << <shift> }`.
fn mk_shl_usize_fn(name: &str, shift: u128, ty_usize: TyId) -> Function {
    let sp = dummy_span();
    Function {
        name: name.to_owned(),
        sig: FnSig {
            params: vec![ty_usize],
            result: ty_usize,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 1,
            locals: vec![
                LocalDecl {
                    ty: ty_usize,
                    name: Some("x".to_owned()),
                },
                LocalDecl {
                    ty: ty_usize,
                    name: Some("out".to_owned()),
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: ty_usize,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(1)),
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::Binary {
                                op: BinOp::Shl,
                                lhs: Operand::Copy(Place::local(Local(0))),
                                rhs: Operand::Const(ConstValue::Int {
                                    ty: IntTy::Usize,
                                    bits: shift,
                                }),
                            },
                        },
                        span: sp,
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(1))),
                },
                terminator_span: sp,
            }],
        },
    }
}

/// Builds an empty-function `VerifiedModule` for lemma-only / Lean-only tests.
fn mk_empty_verified() -> VerifiedModule {
    verify_ir(IrModule::default())
}

/// Builds a two-function `VerifiedModule` (`target_a` and `target_b`).
fn mk_two_target_verified() -> VerifiedModule {
    let mut tys = TyTable::new();
    let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));
    let ir = IrModule {
        tys,
        functions: vec![
            mk_add_const_i64_fn("target_a", "x", 1, ty_i64),
            mk_add_const_i64_fn("target_b", "y", 2, ty_i64),
        ],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    verify_ir(ir)
}

/// Builds a `VerifiedModule` with a `Catalog` struct behind `@r0`, a suspending `reader`,
/// an independent `pure_fn`, and optionally a `host_writer` that mutates `Catalog.items`.
fn mk_domain_verified(include_host_writer: bool) -> VerifiedModule {
    let mut tys = TyTable::new();
    let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));
    let ty_unit = tys.intern(TyKind::Unit);
    let empty_args = tys.intern_args(GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });
    let cat_adt = tys.add_adt(AdtDef {
        name: "Catalog".to_owned(),
        kind: AdtKind::Record,
        type_params: 0,
        region_params: 0,
        variants: vec![VariantDef {
            name: "Catalog".to_owned(),
            fields: vec![FieldDef {
                name: "items".to_owned(),
                ty: ty_i64,
            }],
        }],
        user_drop: false,
        scope_addr: None,
        is_linear: false,
        not_send: false,
        not_share: false,
    });
    let ty_cat = tys.intern(TyKind::Adt {
        adt: cat_adt,
        args: empty_args,
    });
    let ty_cat_scope = tys.intern(TyKind::ScopePtr {
        region: Region::Param(0),
        addr: ScopeAddr::Native,
        pointee: ty_cat,
    });

    let sp = dummy_span();
    let items_place = Place {
        root: PlaceRoot::Local(Local(0)),
        projections: vec![
            Projection::Deref,
            Projection::Field(FieldRef {
                adt: cat_adt,
                variant: VariantIdx(0),
                field: FieldIdx(0),
                args: empty_args,
            }),
        ],
    };

    // `reader(cat: Catalog@r0, n: i64) -> i64`: reads `cat.items`, yields (`YieldNow`), returns `n + 1`.
    let reader_fn = Function {
        name: "reader".to_owned(),
        sig: FnSig {
            params: vec![ty_cat_scope, ty_i64],
            result: ty_i64,
            type_params: 0,
            region_params: 1,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: vec![StateContractClause::ScopeAccess(Box::new(
                ScopeAccessContract::read_only(0),
            ))],
        },
        body: Body {
            param_count: 2,
            locals: vec![
                LocalDecl {
                    ty: ty_cat_scope,
                    name: Some("cat".to_owned()),
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("n".to_owned()),
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("snap".to_owned()),
                },
                LocalDecl {
                    ty: ty_unit,
                    name: None,
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("out".to_owned()),
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: ty_i64,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(2)),
                            span: sp,
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(2)),
                                value: Rvalue::Use(Operand::Copy(items_place.clone())),
                            },
                            span: sp,
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(3)),
                            span: sp,
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::YieldNow),
                        args: Vec::new(),
                        dest: Place::local(Local(3)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: sp,
                },
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(4)),
                            span: sp,
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(4)),
                                value: Rvalue::Binary {
                                    op: BinOp::Add,
                                    lhs: Operand::Copy(Place::local(Local(2))),
                                    rhs: Operand::Copy(Place::local(Local(1))),
                                },
                            },
                            span: sp,
                        },
                    ],
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(4))),
                    },
                    terminator_span: sp,
                },
            ],
        },
    };

    let pure_fn = mk_add_const_i64_fn("pure_fn", "y", 3, ty_i64);
    let mut functions = vec![reader_fn, pure_fn];

    if include_host_writer {
        let writer_fn = Function {
            name: "host_writer".to_owned(),
            sig: FnSig {
                params: vec![ty_cat_scope],
                result: ty_unit,
                type_params: 0,
                region_params: 1,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![StateContractClause::ScopeAccess(Box::new(
                    ScopeAccessContract::full_write(0),
                ))],
            },
            body: Body {
                param_count: 1,
                locals: vec![LocalDecl {
                    ty: ty_cat_scope,
                    name: Some("cat".to_owned()),
                }],
                captures: Vec::new(),
                closure: None,
                result: ty_unit,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::Assign {
                            dest: items_place,
                            value: Rvalue::Use(Operand::Const(ConstValue::Int {
                                ty: IntTy::I64,
                                bits: 99,
                            })),
                        },
                        span: sp,
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Const(ConstValue::Unit),
                    },
                    terminator_span: sp,
                }],
            },
        };
        functions.push(writer_fn);
    }

    let ir = IrModule {
        tys,
        functions,
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    verify_ir(ir)
}

/// Builds a `VerifiedModule` containing `dyn Handler`, `use_dyn(h: dyn Handler^, x: i64) -> i64`,
/// an independent `pure_fn(y: i64) -> i64`, and either 1 or 2 concrete `DynImpl` vtables.
fn mk_dyn_verified(include_second_impl: bool) -> VerifiedModule {
    let mut tys = TyTable::new();
    let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));
    let empty_args = tys.intern_args(GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });

    let dyn_id = tys.add_dyn(DynDef {
        name: "Handler".to_owned(),
        trait_args: Vec::new(),
        slots: vec![DynSlotSig {
            name: "score".to_owned(),
            receiver: Some(Mutability::Shared),
            params: Vec::new(),
            result: ty_i64,
            sync_only: true,
            scope_contracts: Vec::new(),
        }],
    });
    let ty_dyn = tys.intern(TyKind::Dyn {
        def: dyn_id,
        regions: Vec::new(),
    });
    let ty_dyn_ref = tys.intern(TyKind::Ref {
        region: Region::Param(0),
        mutability: Mutability::Shared,
        pointee: ty_dyn,
    });

    let impl_a_adt = tys.add_adt(AdtDef {
        name: "ImplA".to_owned(),
        kind: AdtKind::Record,
        type_params: 0,
        region_params: 0,
        variants: vec![VariantDef {
            name: "ImplA".to_owned(),
            fields: vec![FieldDef {
                name: "v".to_owned(),
                ty: ty_i64,
            }],
        }],
        user_drop: false,
        scope_addr: None,
        is_linear: false,
        not_send: false,
        not_share: false,
    });
    let ty_impl_a = tys.intern(TyKind::Adt {
        adt: impl_a_adt,
        args: empty_args,
    });
    let ty_impl_a_ref = tys.intern(TyKind::Ref {
        region: Region::Param(0),
        mutability: Mutability::Shared,
        pointee: ty_impl_a,
    });

    let sp = dummy_span();
    let mk_slot_fn = |name: &str, self_ref_ty: TyId, concrete_ty: TyId, ret_val: i64| Function {
        name: name.to_owned(),
        sig: FnSig {
            params: vec![self_ref_ty],
            result: ty_i64,
            type_params: 0,
            region_params: 1,
            role: FnRole::DynSlotImpl {
                dyn_id,
                concrete_ty,
                slot: 0,
            },
            resume_mode: ResumeMode::Local,
            state_contracts: vec![StateContractClause::SyncOnly],
        },
        body: Body {
            param_count: 1,
            locals: vec![LocalDecl {
                ty: self_ref_ty,
                name: Some("self".to_owned()),
            }],
            captures: Vec::new(),
            closure: None,
            result: ty_i64,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: Vec::new(),
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Int {
                        ty: IntTy::I64,
                        bits: ret_val as u128,
                    }),
                },
                terminator_span: sp,
            }],
        },
    };

    // `use_dyn(h: dyn Handler^, x: i64) -> i64 { x + 1 }`
    let use_dyn_fn = Function {
        name: "use_dyn".to_owned(),
        sig: FnSig {
            params: vec![ty_dyn_ref, ty_i64],
            result: ty_i64,
            type_params: 0,
            region_params: 1,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 2,
            locals: vec![
                LocalDecl {
                    ty: ty_dyn_ref,
                    name: Some("h".to_owned()),
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("x".to_owned()),
                },
                LocalDecl {
                    ty: ty_i64,
                    name: Some("out".to_owned()),
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: ty_i64,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(2)),
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(2)),
                            value: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Copy(Place::local(Local(1))),
                                rhs: Operand::Const(ConstValue::Int {
                                    ty: IntTy::I64,
                                    bits: 1,
                                }),
                            },
                        },
                        span: sp,
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(2))),
                },
                terminator_span: sp,
            }],
        },
    };

    let pure_fn = mk_add_const_i64_fn("pure_fn", "y", 2, ty_i64);
    let impl_a_fn = mk_slot_fn("ImplA::score", ty_impl_a_ref, ty_impl_a, 10);

    let mut functions = vec![use_dyn_fn, pure_fn, impl_a_fn];
    let mut dyn_impls = vec![DynImpl {
        dyn_id,
        concrete_ty: ty_impl_a,
        methods: vec![FnId(2)],
    }];

    if include_second_impl {
        let impl_b_adt = tys.add_adt(AdtDef {
            name: "ImplB".to_owned(),
            kind: AdtKind::Record,
            type_params: 0,
            region_params: 0,
            variants: vec![VariantDef {
                name: "ImplB".to_owned(),
                fields: vec![FieldDef {
                    name: "w".to_owned(),
                    ty: ty_i64,
                }],
            }],
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
        });
        let ty_impl_b = tys.intern(TyKind::Adt {
            adt: impl_b_adt,
            args: empty_args,
        });
        let ty_impl_b_ref = tys.intern(TyKind::Ref {
            region: Region::Param(0),
            mutability: Mutability::Shared,
            pointee: ty_impl_b,
        });
        let impl_b_fn = mk_slot_fn("ImplB::score", ty_impl_b_ref, ty_impl_b, 20);
        functions.push(impl_b_fn);
        dyn_impls.push(DynImpl {
            dyn_id,
            concrete_ty: ty_impl_b,
            methods: vec![FnId(3)],
        });
    }

    let ir = IrModule {
        tys,
        functions,
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls,
    };
    verify_ir(ir)
}

// ============================================================================
// Gate 1: Private `#proof` edit cutoff (independent + provider/consumer) & cold/warm parity
// ============================================================================

#[test]
fn gate1_private_proof_edit_cutoff_and_cold_warm_parity() {
    let verified = mk_two_target_verified();
    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();

    let src_v1 = r#"
#lemma lem_a(x: i64) {
    requires x >= 0
    ensures x + 1 > 0
    #proof { smt }
}

#lemma lem_b(x: i64) {
    requires x >= 0
    ensures x + 2 > 0
    #proof {
        have h: x + 1 > 0 by { apply lem_a(x) }
        smt
    }
}

#spec target_a {
    requires x >= 0
    ensures result > 0
    #proof { assert x + 1 > 0 }
}

#spec target_b {
    requires y >= 0
    ensures result > 1
}
"#;
    let ast_v1 = parse_zil(src_v1);
    let cold_v1 =
        prove_module_with_cache("g1", &verified, &ast_v1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(
        cold_v1.verdict(),
        ProveVerdict::Proved,
        "cold v1 failures: {:?}",
        cold_v1.trust_ledger.failures
    );
    assert!(cold_v1.reuse_stats.vc_fresh_solves >= 4);
    assert_eq!(cold_v1.reuse_stats.vc_replayed_alethe, 0);
    assert!(
        cold_v1
            .trust_ledger
            .smt_checked_proofs
            .iter()
            .all(|r| r.origin == ProofOrigin::Fresh)
    );

    // Edit ONLY target A's private `#proof` (BOTH `lem_a` and `target_a`), preserving their exact
    // public contracts (`lem_a` statement and `target_a` requires/ensures)!
    let src_v2 = r#"
#lemma lem_a(x: i64) {
    requires x >= 0
    ensures x + 1 > 0
    #proof {
        assert x + 1 >= 1
        smt
    }
}

#lemma lem_b(x: i64) {
    requires x >= 0
    ensures x + 2 > 0
    #proof {
        have h: x + 1 > 0 by { apply lem_a(x) }
        smt
    }
}

#spec target_a {
    requires x >= 0
    ensures result > 0
    #proof { assert x + 1 >= 1 }
}

#spec target_b {
    requires y >= 0
    ensures result > 1
}
"#;
    let ast_v2 = parse_zil(src_v2);
    let warm_v2 =
        prove_module_with_cache("g1", &verified, &ast_v2, src_v2, &[], &opts, Some(&cache));
    assert_eq!(
        warm_v2.verdict(),
        ProveVerdict::Proved,
        "warm v2 failures: {:?}",
        warm_v2.trust_ledger.failures
    );

    // Consumer `lem_b` AND independent `target_b` MUST replay from Alethe cache!
    assert!(
        warm_v2.reuse_stats.vc_replayed_alethe >= 2,
        "expected both lem_b and target_b to replay Alethe proofs, got {:?}",
        warm_v2.reuse_stats
    );

    // Brand-new COLD run on the exact same edited v2 source for strict cold/warm parity!
    let fresh_cold_v2 = prove_module_with_cache("g1", &verified, &ast_v2, src_v2, &[], &opts, None);
    assert_eq!(warm_v2.verdict(), fresh_cold_v2.verdict());
    assert!(
        warm_v2.reuse_stats.vc_fresh_solves < fresh_cold_v2.reuse_stats.vc_fresh_solves,
        "warm fresh solves ({}) must be strictly fewer than cold fresh solves ({})",
        warm_v2.reuse_stats.vc_fresh_solves,
        fresh_cold_v2.reuse_stats.vc_fresh_solves
    );
    assert_eq!(
        warm_v2.trust_ledger.obligations,
        fresh_cold_v2.trust_ledger.obligations
    );
    assert_eq!(
        warm_v2.trust_ledger.axioms,
        fresh_cold_v2.trust_ledger.axioms
    );
    assert_eq!(
        warm_v2.trust_ledger.stability_assumptions,
        fresh_cold_v2.trust_ledger.stability_assumptions
    );
    assert!(
        warm_v2
            .trust_ledger
            .semantic_eq(&fresh_cold_v2.trust_ledger),
        "warm TrustLedger must match cold TrustLedger semantically"
    );

    // Verify `lem_b` and `target_b` records carry `ProofOrigin::Replayed` while `lem_a`/`target_a` are `Fresh`.
    let lem_a_rec = warm_v2
        .trust_ledger
        .kernel_checked_lemmas
        .iter()
        .find(|r| r.obligation == "lemma::lem_a")
        .expect("lem_a record");
    let lem_b_rec = warm_v2
        .trust_ledger
        .kernel_checked_lemmas
        .iter()
        .find(|r| r.obligation == "lemma::lem_b")
        .expect("lem_b record");
    assert_eq!(lem_a_rec.origin, ProofOrigin::Fresh);
    assert_eq!(lem_b_rec.origin, ProofOrigin::Replayed);

    let target_a_rec = warm_v2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("target_a"))
        .expect("target_a smt record");
    let target_b_rec = warm_v2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("target_b"))
        .expect("target_b smt record");
    assert_eq!(target_a_rec.origin, ProofOrigin::Fresh);
    assert_eq!(target_b_rec.origin, ProofOrigin::Replayed);

    // Verify JSON output surfaces `origin` and `reuse` counters!
    let json = warm_v2
        .trust_ledger
        .to_json(&warm_v2.metrics, warm_v2.level, warm_v2.strict);
    assert!(
        json.contains("\"origin\":\"Replayed\""),
        "JSON missing Replayed origin: {json}"
    );
    assert!(
        json.contains("\"vc_replayed_alethe\":"),
        "JSON missing vc_replayed_alethe"
    );
}

// ============================================================================
// Gate 2: Editing an unfolded `#model` body invalidates dependent goals
// ============================================================================

#[test]
fn gate2_editing_unfolded_model_body_invalidates_dependents_only() {
    let verified = mk_empty_verified();
    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();

    let src_v1 = r#"
#model fn bump(x: i64) -> i64 {
    x + 1
}

#lemma bump_gt(x: i64) {
    requires x >= 0
    ensures bump(x) > x
    #proof { smt }
}

#lemma indep_lem(y: i64) {
    requires y >= 0
    ensures y + 5 > y
    #proof { smt }
}
"#;
    let ast_v1 = parse_zil(src_v1);
    let r1 = prove_module_with_cache("g2", &verified, &ast_v1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(
        r1.verdict(),
        ProveVerdict::Proved,
        "v1 failures: {:?}",
        r1.trust_ledger.failures
    );
    assert_eq!(r1.reuse_stats.vc_fresh_solves, 2);

    // Edit unfolded `#model fn bump` body to `x + 2`: `bump_gt` MUST solve fresh, `indep_lem` MUST replay!
    let src_v2 = r#"
#model fn bump(x: i64) -> i64 {
    x + 2
}

#lemma bump_gt(x: i64) {
    requires x >= 0
    ensures bump(x) > x
    #proof { smt }
}

#lemma indep_lem(y: i64) {
    requires y >= 0
    ensures y + 5 > y
    #proof { smt }
}
"#;
    let ast_v2 = parse_zil(src_v2);
    let r2 = prove_module_with_cache("g2", &verified, &ast_v2, src_v2, &[], &opts, Some(&cache));
    assert_eq!(r2.verdict(), ProveVerdict::Proved);
    assert_eq!(
        r2.reuse_stats.vc_fresh_solves, 1,
        "only bump_gt should solve fresh"
    );
    assert_eq!(
        r2.reuse_stats.vc_replayed_alethe, 1,
        "indep_lem should replay"
    );

    // Break unfolded `#model fn bump` body to `x - 1`: `bump_gt` MUST FAIL (never falsely replay)!
    let src_bad = r#"
#model fn bump(x: i64) -> i64 {
    x - 1
}

#lemma bump_gt(x: i64) {
    requires x >= 0
    ensures bump(x) > x
    #proof { smt }
}

#lemma indep_lem(y: i64) {
    requires y >= 0
    ensures y + 5 > y
    #proof { smt }
}
"#;
    let ast_bad = parse_zil(src_bad);
    let r_bad =
        prove_module_with_cache("g2", &verified, &ast_bad, src_bad, &[], &opts, Some(&cache));
    assert_eq!(
        r_bad.verdict(),
        ProveVerdict::Failed,
        "broken model MUST fail bump_gt"
    );
    assert_eq!(r_bad.reuse_stats.vc_fresh_solves, 1);
    assert_eq!(r_bad.reuse_stats.vc_replayed_alethe, 1);
    assert!(
        r_bad.reuse_stats.revoked_obligations >= 1,
        "broken bump_gt must increment revoked_obligations"
    );
}

// ============================================================================
// Gate 3: Deleting/revoking a `#lemma` invalidates dependent goals
// ============================================================================

#[test]
fn gate3_deleting_lemma_invalidates_dependents_and_counts_revocations() {
    let verified = mk_two_target_verified();
    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();

    let src_with_lemma = r#"
#lemma helper_pos(x: i64) {
    requires x >= 0
    ensures x + 1 > 0
    #proof { smt }
}

#lemma consumer_lem(x: i64) {
    requires x >= 0
    ensures x + 2 > 0
    #proof {
        have h: x + 1 > 0 by { apply helper_pos(x) }
        smt
    }
}

#spec target_a {
    requires x >= 0
    ensures result > 0
    #proof { apply helper_pos(x) }
}

#spec target_b {
    requires y >= 0
    ensures result > 1
}
"#;
    let ast1 = parse_zil(src_with_lemma);
    let r1 = prove_module_with_cache(
        "g3",
        &verified,
        &ast1,
        src_with_lemma,
        &[],
        &opts,
        Some(&cache),
    );
    assert_eq!(
        r1.verdict(),
        ProveVerdict::Proved,
        "r1 failures: {:?}",
        r1.trust_ledger.failures
    );
    let target_a_slice_before = r1
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "target_a")
        .expect("target_a goal")
        .dependency_slice_fp;

    // Delete `helper_pos`: BOTH `consumer_lem` AND `target_a`'s proof MUST fail & invalidate,
    // while unrelated `target_b` replays!
    let src_deleted = r#"
#lemma consumer_lem(x: i64) {
    requires x >= 0
    ensures x + 2 > 0
    #proof {
        have h: x + 1 > 0 by { apply helper_pos(x) }
        smt
    }
}

#spec target_a {
    requires x >= 0
    ensures result > 0
    #proof { apply helper_pos(x) }
}

#spec target_b {
    requires y >= 0
    ensures result > 1
}
"#;
    let ast2 = parse_zil(src_deleted);
    let r2 = prove_module_with_cache(
        "g3",
        &verified,
        &ast2,
        src_deleted,
        &[],
        &opts,
        Some(&cache),
    );
    assert_eq!(
        r2.verdict(),
        ProveVerdict::Failed,
        "deleting referenced lemma MUST fail"
    );
    let target_a_slice_after = r2
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "target_a")
        .expect("target_a goal")
        .dependency_slice_fp;
    assert_ne!(
        target_a_slice_before, target_a_slice_after,
        "deleting referenced lemma MUST change target_a dependency_slice_fp"
    );
    assert!(
        r2.reuse_stats.revoked_obligations >= 2,
        "expected helper_pos + consumer_lem revocations, got {:?}",
        r2.reuse_stats
    );
    assert!(
        r2.reuse_stats.vc_replayed_alethe >= 1,
        "unrelated target_b should still replay"
    );
}

// ============================================================================
// Gate 4: Strengthening `requires` / assumptions invalidates & rejects vacuity
// ============================================================================

#[test]
fn gate4_strengthening_requires_invalidates_and_catches_vacuity() {
    let verified = mk_two_target_verified();
    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();

    let src_v1 = r#"
#spec target_a {
    requires x >= 0
    ensures result > 0
}
"#;
    let ast1 = parse_zil(src_v1);
    let r1 = prove_module_with_cache("g4", &verified, &ast1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(r1.verdict(), ProveVerdict::Proved);
    assert!(r1.reuse_stats.vc_fresh_solves >= 1);

    // Strengthen `requires` to `x >= 10`: MUST miss cache and solve fresh!
    let src_v2 = r#"
#spec target_a {
    requires x >= 10
    ensures result > 0
}
"#;
    let ast2 = parse_zil(src_v2);
    let r2 = prove_module_with_cache("g4", &verified, &ast2, src_v2, &[], &opts, Some(&cache));
    assert_eq!(r2.verdict(), ProveVerdict::Proved);
    assert_eq!(
        r2.reuse_stats.vc_replayed_alethe, 0,
        "changed requires MUST NOT replay old proof"
    );
    assert!(r2.reuse_stats.vc_fresh_solves >= 1);

    // Contradictory `requires`: MUST be rejected as vacuous!
    let src_vac = r#"
#spec target_a {
    requires x > 10 && x < 5
    ensures result > 0
}
"#;
    let ast3 = parse_zil(src_vac);
    let r3 = prove_module_with_cache("g4", &verified, &ast3, src_vac, &[], &opts, Some(&cache));
    assert_eq!(
        r3.verdict(),
        ProveVerdict::Failed,
        "vacuous requires MUST fail"
    );
}

// ============================================================================
// Gate 5: Changing `stable` scope invalidates and fails domain stability
// ============================================================================

#[test]
fn gate5_changing_stable_scope_invalidates_and_rejects() {
    let verified = mk_domain_verified(true);
    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();

    let src_ok = r#"
#spec reader {
    stable cat.items
    requires cat.items >= 0 && n > 0
    ensures result > 0
}
#spec pure_fn {
    requires y >= 0
    ensures result > 0
}
"#;
    let ast1 = parse_zil(src_ok);
    let r1 = prove_module_with_cache("g5", &verified, &ast1, src_ok, &[], &opts, Some(&cache));
    assert_eq!(
        r1.verdict(),
        ProveVerdict::Proved,
        "stable reader should pass: {:?}",
        r1.trust_ledger.failures
    );
    let reader_slice_1 = r1
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "reader")
        .expect("reader goal")
        .dependency_slice_fp;

    // Change `stable cat.items` -> `stable other.items`: `reader` MUST invalidate & FAIL stability,
    // while `pure_fn` replays!
    let src_bad = r#"
#spec reader {
    stable other.items
    requires cat.items >= 0 && n > 0
    ensures result > 0
}
#spec pure_fn {
    requires y >= 0
    ensures result > 0
}
"#;
    let ast2 = parse_zil(src_bad);
    let r2 = prove_module_with_cache("g5", &verified, &ast2, src_bad, &[], &opts, Some(&cache));
    assert_eq!(
        r2.verdict(),
        ProveVerdict::Failed,
        "wrong stable scope MUST fail domain stability"
    );
    let reader_slice_2 = r2
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "reader")
        .expect("reader goal")
        .dependency_slice_fp;
    assert_ne!(
        reader_slice_1, reader_slice_2,
        "changing stable scope MUST change reader dependency_slice_fp"
    );
    assert!(
        r2.reuse_stats.vc_replayed_alethe >= 1,
        "unrelated pure_fn should still replay"
    );
}

// ============================================================================
// Gate 6: Adding a new domain writer OR changing a `dyn` impl invalidates affected goals
// ============================================================================

#[test]
fn gate6_adding_domain_writer_and_changing_dyn_impl_invalidate_affected_only() {
    // Part A: Adding a new domain writer to `Catalog.items` invalidates `reader` while `pure_fn` replays!
    let cache_dom = SessionProofCache::new();
    let opts = strict_cvc5_opts();
    let src_dom = r#"
#spec reader {
    requires cat.items >= 0 && n > 0
    ensures result > 0
}
#spec pure_fn {
    requires y >= 0
    ensures result > 0
}
"#;
    let ast_dom = parse_zil(src_dom);

    let verified_no_writer = mk_domain_verified(false);
    let r1 = prove_module_with_cache(
        "g6_dom",
        &verified_no_writer,
        &ast_dom,
        src_dom,
        &[],
        &opts,
        Some(&cache_dom),
    );
    assert_eq!(
        r1.verdict(),
        ProveVerdict::Proved,
        "no writer -> reader passes: {:?}",
        r1.trust_ledger.failures
    );
    let reader_fp_1 = r1
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "reader")
        .expect("reader goal")
        .dependency_slice_fp;

    // Now add `host_writer` writing `Catalog.items`:
    let verified_with_writer = mk_domain_verified(true);
    let r2 = prove_module_with_cache(
        "g6_dom",
        &verified_with_writer,
        &ast_dom,
        src_dom,
        &[],
        &opts,
        Some(&cache_dom),
    );
    assert_eq!(
        r2.verdict(),
        ProveVerdict::Failed,
        "new domain writer without `stable` MUST fail"
    );
    let reader_fp_2 = r2
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "reader")
        .expect("reader goal")
        .dependency_slice_fp;
    assert_ne!(
        reader_fp_1, reader_fp_2,
        "adding domain writer MUST change reader dependency_slice_fp"
    );
    assert!(
        r2.reuse_stats.vc_fresh_solves >= 1,
        "reader must re-solve fresh after new domain writer"
    );
    assert!(
        r2.reuse_stats.vc_replayed_alethe >= 1,
        "unrelated pure_fn must replay"
    );

    // Part B: Adding a new `DynImpl` for `dyn Handler` invalidates `use_dyn`, while `pure_fn` replays!
    let cache_dyn = SessionProofCache::new();
    let src_dyn = r#"
#spec use_dyn {
    requires x >= 0
    ensures result > 0
}
#spec pure_fn {
    requires y >= 0
    ensures result > 0
}
"#;
    let ast_dyn = parse_zil(src_dyn);

    let dyn_v1 = mk_dyn_verified(false);
    let d1 = prove_module_with_cache(
        "g6_dyn",
        &dyn_v1,
        &ast_dyn,
        src_dyn,
        &[],
        &opts,
        Some(&cache_dyn),
    );
    assert_eq!(
        d1.verdict(),
        ProveVerdict::Proved,
        "dyn v1 failures: {:?}",
        d1.trust_ledger.failures
    );
    let use_dyn_fp_1 = d1
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "use_dyn")
        .expect("use_dyn goal")
        .dependency_slice_fp;

    let dyn_v2 = mk_dyn_verified(true);
    let d2 = prove_module_with_cache(
        "g6_dyn",
        &dyn_v2,
        &ast_dyn,
        src_dyn,
        &[],
        &opts,
        Some(&cache_dyn),
    );
    assert_eq!(d2.verdict(), ProveVerdict::Proved);
    let use_dyn_fp_2 = d2
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "use_dyn")
        .expect("use_dyn goal")
        .dependency_slice_fp;
    assert_ne!(
        use_dyn_fp_1, use_dyn_fp_2,
        "adding a new DynImpl MUST change use_dyn dependency_slice_fp"
    );
    assert!(
        d2.reuse_stats.vc_fresh_solves >= 1,
        "use_dyn must solve fresh after DynImpl change"
    );
    assert!(
        d2.reuse_stats.vc_replayed_alethe >= 1,
        "unrelated pure_fn must replay"
    );
    let use_dyn_rec = d2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("use_dyn"))
        .expect("use_dyn record");
    let pure_rec = d2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("pure_fn"))
        .expect("pure_fn record");
    assert_eq!(use_dyn_rec.origin, ProofOrigin::Fresh);
    assert_eq!(pure_rec.origin, ProofOrigin::Replayed);
}

// ============================================================================
// Gate 7: Toggling `--strict` rejects `SmtTrusted` + tampered Alethe falls back to fresh cvc5
// ============================================================================

#[test]
fn gate7_strict_toggle_rejects_smt_trusted_and_tampered_alethe_falls_back() {
    let verified = mk_two_target_verified();
    let cache = SessionProofCache::new();
    let src = r#"
#spec target_a {
    requires x >= 0
    ensures result > 0
}
"#;
    let ast = parse_zil(src);

    // Run 1: Non-strict Z3 populates `SmtTrusted` in session cache.
    let z3_opts = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Z3,
        strict: false,
        ..ProveOptions::default()
    };
    let r_z3 = prove_module_with_cache("g7", &verified, &ast, src, &[], &z3_opts, Some(&cache));
    assert_eq!(r_z3.verdict(), ProveVerdict::Proved);
    assert!(r_z3.reuse_stats.vc_fresh_solves >= 1);

    // Run 2: `--strict` (cvc5) on the SAME cache MUST reject `SmtTrusted` (`vc_strict_trust_rejections >= 1`)
    // and upgrade the slot to a real verified `AletheProof`!
    let strict_opts = strict_cvc5_opts();
    let r_strict1 =
        prove_module_with_cache("g7", &verified, &ast, src, &[], &strict_opts, Some(&cache));
    assert_eq!(r_strict1.verdict(), ProveVerdict::Proved);
    assert!(
        r_strict1.reuse_stats.vc_strict_trust_rejections >= 1,
        "strict mode MUST reject cached SmtTrusted, got {:?}",
        r_strict1.reuse_stats
    );
    assert!(r_strict1.reuse_stats.vc_fresh_solves >= 1);
    assert_eq!(r_strict1.reuse_stats.vc_replayed_alethe, 0);

    // Run 3: Hot `--strict` re-run replays the upgraded `AletheProof` with ZERO fresh solves!
    let r_strict2 =
        prove_module_with_cache("g7", &verified, &ast, src, &[], &strict_opts, Some(&cache));
    assert_eq!(r_strict2.verdict(), ProveVerdict::Proved);
    assert!(r_strict2.reuse_stats.vc_replayed_alethe >= 1);
    assert_eq!(r_strict2.reuse_stats.vc_fresh_solves, 0);

    // Run 4: Tamper the cached `AletheProof` in `SessionProofCache` -> MUST reject, evict,
    // increment `vc_replay_rejections >= 1`, and fall back to fresh `cvc5` cleanly!
    for key in cache.vc_keys() {
        if let Some((
            CachedProofArtifact::AletheProof {
                expected_asserts_fp,
                ..
            },
            _,
        )) = cache.get_vc(key)
        {
            cache.replace_vc_artifact(
                key,
                CachedProofArtifact::AletheProof {
                    proof_text: "unsat\n((step t1 (cl) :rule hole))\n".to_owned(),
                    expected_asserts_fp,
                    retried_no_arith_rewrite: false,
                },
            );
        }
    }
    let r_tampered =
        prove_module_with_cache("g7", &verified, &ast, src, &[], &strict_opts, Some(&cache));
    assert_eq!(
        r_tampered.verdict(),
        ProveVerdict::Proved,
        "tampered cache entry must fall back to fresh cvc5 and succeed"
    );
    assert!(
        r_tampered.reuse_stats.vc_replay_rejections >= 1,
        "tampered AletheProof MUST increment vc_replay_rejections, got {:?}",
        r_tampered.reuse_stats
    );
    assert!(r_tampered.reuse_stats.vc_fresh_solves >= 1);
    assert_eq!(r_tampered.reuse_stats.vc_replayed_alethe, 0);
}

// ============================================================================
// Gate 8: Cross-process wire replay (`CrossProcessReplayCache`)
// ============================================================================

#[test]
fn gate8_cross_process_replay_persists_alethe_refuses_smt_trusted_and_runs_live_sat_h() {
    let verified = mk_two_target_verified();
    let src = r#"
#spec target_a {
    requires x >= 0
    ensures result > 0
}
"#;
    let ast = parse_zil(src);

    // 1. Direct wire refusal of `SmtTrusted`:
    let trusted_art = CachedProofArtifact::SmtTrusted {
        solver: SmtSolver::Z3,
        solver_version: live_solver_version(SmtSolver::Z3).to_owned(),
        vacuity: zil_prove::VacuityStatus::Satisfiable,
    };
    assert!(matches!(
        encode_replayable_artifact(&trusted_art),
        Err(ProofWireError::NonReplayableArtifact(_))
    ));

    // 2. Populate a session with `--strict` Alethe (note `requires_sat` stores `SmtTrusted` +
    //    `ensures_0` stores `AletheProof`, plus `SAT(H)` premises).
    let session = SessionProofCache::new();
    let opts = strict_cvc5_opts();
    let cold = prove_module_with_cache("g8", &verified, &ast, src, &[], &opts, Some(&session));
    assert_eq!(cold.verdict(), ProveVerdict::Proved);
    assert!(session.vc_count() >= 1);

    // 3. Export through deterministic wire codec into a brand-new `CrossProcessReplayCache`:
    //    `SmtTrusted` (`requires_sat`) is refused, `AletheProof` survives wire round-trip,
    //    and `get_premise_sat` ALWAYS returns `None`!
    let xproc = session.export_cross_process_replay();
    assert!(
        xproc.vc_blob_count() >= 1,
        "AletheProof blob must serialize across processes"
    );
    assert!(
        xproc.rejected_non_replayable_puts() >= 1,
        "SmtTrusted requires_sat entry must be refused by CrossProcessReplayCache"
    );

    // 4. Replay in a simulated fresh process against `CrossProcessReplayCache`:
    //    `ensures_0` replays `AletheProof` via live `verify_alethe_proof` while `SAT(H)` runs live!
    let replayed = prove_module_with_cache("g8", &verified, &ast, src, &[], &opts, Some(&xproc));
    assert_eq!(replayed.verdict(), ProveVerdict::Proved);
    assert!(
        replayed.reuse_stats.vc_replayed_alethe >= 1,
        "cross-process AletheProof must replay, got {:?}",
        replayed.reuse_stats
    );
    assert_eq!(
        replayed.reuse_stats.vc_replayed_smt_trusted, 0,
        "cross-process cache MUST NEVER replay SmtTrusted"
    );
    assert!(replayed.trust_ledger.semantic_eq(&cold.trust_ledger));

    // 5. Corrupting wire bytes in `CrossProcessReplayCache` fails checksum & falls back cleanly!
    let corrupted_cache = CrossProcessReplayCache::new();
    for key in session.vc_keys() {
        if let Some((art @ CachedProofArtifact::AletheProof { .. }, _)) = session.get_vc(key) {
            let mut blob = encode_replayable_artifact(&art).expect("encode");
            blob[16] ^= 0xFF;
            assert_eq!(
                decode_replayable_artifact(&blob),
                Err(ProofWireError::ChecksumMismatch)
            );
            corrupted_cache.insert_raw_vc_blob(key, blob);
        }
    }
    let after_corrupt = prove_module_with_cache(
        "g8",
        &verified,
        &ast,
        src,
        &[],
        &opts,
        Some(&corrupted_cache),
    );
    assert_eq!(after_corrupt.verdict(), ProveVerdict::Proved);
    assert_eq!(after_corrupt.reuse_stats.vc_replayed_alethe, 0);
    assert!(after_corrupt.reuse_stats.vc_fresh_solves >= 1);
}

// ============================================================================
// Gate 9: Target `pointer_width: 64 -> 32` invalidates & enforces exact 32-bit semantics
// ============================================================================

#[test]
fn gate9_pointer_width_64_to_32_invalidates_and_enforces_exact_bounds() {
    // Check wrapping helper explicitly distinguishes 32-bit vs 64-bit `usize`:
    assert_ne!(
        smt_wrap_int_for_width("x", IntTy::Usize, 64),
        smt_wrap_int_for_width("x", IntTy::Usize, 32)
    );
    assert!(smt_wrap_int_for_width("x", IntTy::Usize, 32).contains("4294967296"));

    // Build `fn shift40(x: usize) -> usize { x << 40 }` with `#spec shift40 { no_trap }`:
    // Valid on 64-bit (`40 < 64`), MUST TRAP / FAIL on 32-bit (`40 >= 32`)!
    let mut tys = TyTable::new();
    let ty_usize = tys.intern(TyKind::Int(IntTy::Usize));
    let ir = IrModule {
        tys,
        functions: vec![mk_shl_usize_fn("shift40", 40, ty_usize)],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let verified = verify_ir(ir);
    let src_shift = r#"
#spec shift40 {
    no_trap
}
"#;
    let ast_shift = parse_zil(src_shift);
    let cache = SessionProofCache::new();

    // 64-bit run: passes & caches!
    let opts_64 = ProveOptions {
        pointer_width: 64,
        ..strict_cvc5_opts()
    };
    let r64 = prove_module_with_cache(
        "g9_shift",
        &verified,
        &ast_shift,
        src_shift,
        &[],
        &opts_64,
        Some(&cache),
    );
    assert_eq!(
        r64.verdict(),
        ProveVerdict::Proved,
        "shift by 40 is valid on 64-bit usize"
    );
    assert!(r64.reuse_stats.vc_fresh_solves >= 1);

    // Switch to 32-bit on the SAME cache: MUST miss cache and FAIL!
    let opts_32 = ProveOptions {
        pointer_width: 32,
        ..strict_cvc5_opts()
    };
    let r32 = prove_module_with_cache(
        "g9_shift",
        &verified,
        &ast_shift,
        src_shift,
        &[],
        &opts_32,
        Some(&cache),
    );
    assert_eq!(
        r32.verdict(),
        ProveVerdict::Failed,
        "shift by 40 MUST FAIL on 32-bit usize"
    );
    assert_eq!(
        r32.reuse_stats.vc_replayed_alethe, 0,
        "64-bit proof MUST NOT replay on 32-bit target"
    );
    assert!(r32.reuse_stats.vc_fresh_solves >= 1);

    // Also test quantified `usize` bounds: `forall x: usize, x <= 4294967295`
    // holds on 32-bit (`pointer_width = 32`) and FAILS on 64-bit (`pointer_width = 64`)!
    let empty_v = mk_empty_verified();
    let quant_src = r#"
#lemma usize_fits_u32() {
    ensures forall x: usize, x <= 4294967295
    #proof { smt }
}
"#;
    let quant_ast = parse_zil(quant_src);
    let q_cache = SessionProofCache::new();

    let z3_32 = ProveOptions {
        solver: SmtSolver::Z3,
        strict: false,
        pointer_width: 32,
        ..ProveOptions::default()
    };
    let q32 = prove_module_with_cache(
        "g9_q",
        &empty_v,
        &quant_ast,
        quant_src,
        &[],
        &z3_32,
        Some(&q_cache),
    );
    assert_eq!(
        q32.verdict(),
        ProveVerdict::Proved,
        "usize <= u32::MAX holds on 32-bit"
    );

    let z3_64 = ProveOptions {
        solver: SmtSolver::Z3,
        strict: false,
        pointer_width: 64,
        ..ProveOptions::default()
    };
    let q64 = prove_module_with_cache(
        "g9_q",
        &empty_v,
        &quant_ast,
        quant_src,
        &[],
        &z3_64,
        Some(&q_cache),
    );
    assert_eq!(
        q64.verdict(),
        ProveVerdict::Failed,
        "usize <= u32::MAX MUST FAIL on 64-bit"
    );
    assert_eq!(q64.reuse_stats.vc_replayed_smt_trusted, 0);
}

// ============================================================================
// Gate 10: Real Lean 4.37.1 L4 receipt replay, invalidation, & disk tampering
// ============================================================================

#[test]
fn gate10_real_lean_receipt_replay_invalidation_and_tamper_rejection() {
    assert!(
        resolve_lean_binary().is_some(),
        "real `lean` binary must be installed on PATH for Gate 10"
    );
    let verified = mk_empty_verified();
    let cache = SessionProofCache::new();
    let lean_dir = temp_dir("gate10");

    let src_v1 = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x > 0)
}
#lemma add_comm_int(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}
"#;
    let ast_v1 = parse_zil(src_v1);
    let opts = ProveOptions {
        level: VerificationLevel::Lean,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: Some(lean_dir.clone()),
        pointer_width: 64,
        ..ProveOptions::default()
    };

    // 1. Cold run executes real `lean` (`lean_fresh_runs >= 1`, `lean_replayed_receipts == 0`).
    let cold = prove_module_with_cache("g10", &verified, &ast_v1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(
        cold.verdict(),
        ProveVerdict::Proved,
        "Lean cold failures: {:?}",
        cold.trust_ledger.failures
    );
    assert_eq!(cold.reuse_stats.lean_fresh_runs, 1);
    assert_eq!(cold.reuse_stats.lean_replayed_receipts, 0);
    assert_eq!(
        cold.trust_ledger.lean_checked_theorems[0].origin,
        ProofOrigin::Fresh
    );

    // 2. Hot re-run replays cached receipt with ZERO external `lean` runs!
    let hot = prove_module_with_cache("g10", &verified, &ast_v1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(hot.verdict(), ProveVerdict::Proved);
    assert_eq!(hot.reuse_stats.lean_replayed_receipts, 1);
    assert_eq!(hot.reuse_stats.lean_fresh_runs, 0);
    assert_eq!(
        hot.trust_ledger.lean_checked_theorems[0].origin,
        ProofOrigin::Replayed
    );
    assert!(hot.trust_ledger.semantic_eq(&cold.trust_ledger));

    // 3. Cross-process Lean replay via `CrossProcessReplayCache` also replays with 0 `lean` runs!
    let xproc = cache.export_cross_process_replay();
    assert_eq!(xproc.lean_blob_count(), 1);
    let xproc_hot =
        prove_module_with_cache("g10", &verified, &ast_v1, src_v1, &[], &opts, Some(&xproc));
    assert_eq!(xproc_hot.verdict(), ProveVerdict::Proved);
    assert_eq!(xproc_hot.reuse_stats.lean_replayed_receipts, 1);
    assert_eq!(xproc_hot.reuse_stats.lean_fresh_runs, 0);

    // 4. Editing `#model` body invalidates transitive_defs_fp and forces fresh `lean` run!
    let src_v2 = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x >= 0)
}
#lemma add_comm_int(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}
"#;
    let ast_v2 = parse_zil(src_v2);
    let edited_model =
        prove_module_with_cache("g10", &verified, &ast_v2, src_v2, &[], &opts, Some(&cache));
    assert_eq!(edited_model.verdict(), ProveVerdict::Proved);
    assert_eq!(edited_model.reuse_stats.lean_fresh_runs, 1);
    assert_eq!(edited_model.reuse_stats.lean_replayed_receipts, 0);

    // 5. Editing theorem statement invalidates and forces fresh `lean` run!
    let src_v3 = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x >= 0)
}
#lemma add_comm_int(a: i64, b: i64) {
    ensures b + a == a + b
    #proof { smt }
}
"#;
    let ast_v3 = parse_zil(src_v3);
    let edited_stmt =
        prove_module_with_cache("g10", &verified, &ast_v3, src_v3, &[], &opts, Some(&cache));
    assert_eq!(
        edited_stmt.verdict(),
        ProveVerdict::Proved,
        "edited_stmt failures: {:?}",
        edited_stmt.trust_ledger.failures
    );
    assert_eq!(edited_stmt.reuse_stats.lean_fresh_runs, 1);
    assert_eq!(edited_stmt.reuse_stats.lean_replayed_receipts, 0);

    // 6. Tampering `.lean` on disk MUST trigger `lean_replay_rejections >= 1` and reject!
    let spec_v3 = zil_prove::lower_spec_module("g10", &ast_v3, &[]).expect("spec lowers");
    let exported = export_lean_module(&spec_v3, &lean_dir).expect("export");
    assert_eq!(exported.len(), 1);
    let thm = &exported[0];
    assert!(
        cache
            .get_lean(lean_cache_key(thm, live_lean_version()))
            .is_some(),
        "receipt should be cached before tampering"
    );
    fs::write(&thm.file_path, "-- tampered on disk!\n").expect("tamper disk file");
    let mut tamper_stats = ProofReuseStats::default();
    let tamper_res = run_lean_verifier_with_cache(thm, Some(&cache), Some(&mut tamper_stats));
    assert!(
        matches!(
            tamper_res,
            Err(ComparatorError::ExportedFileTampered { .. })
        ),
        "tampered .lean file MUST fail with ExportedFileTampered, got {tamper_res:?}"
    );
    assert!(
        tamper_stats.lean_replay_rejections >= 1,
        "tampered .lean file MUST increment lean_replay_rejections, got {tamper_stats:?}"
    );

    let _ = fs::remove_dir_all(&lean_dir);
}

// ============================================================================
// Gate 11: Never-cache failures, vacuity, or uncovered obligations
// ============================================================================

#[test]
fn gate11_never_caches_failures_vacuous_or_uncovered() {
    let verified = mk_two_target_verified();
    let opts = strict_cvc5_opts();

    // 1. Failing postcondition MUST NOT be cached; second run solves fresh again and still fails!
    let fail_cache = SessionProofCache::new();
    let fail_src = r#"
#spec target_a {
    ensures result < result
}
"#;
    let fail_ast = parse_zil(fail_src);
    let f1 = prove_module_with_cache(
        "g11_fail",
        &verified,
        &fail_ast,
        fail_src,
        &[],
        &opts,
        Some(&fail_cache),
    );
    assert_eq!(f1.verdict(), ProveVerdict::Failed);
    assert_eq!(
        fail_cache.vc_count(),
        0,
        "failed VC MUST NEVER be stored in cache"
    );
    let f2 = prove_module_with_cache(
        "g11_fail",
        &verified,
        &fail_ast,
        fail_src,
        &[],
        &opts,
        Some(&fail_cache),
    );
    assert_eq!(f2.verdict(), ProveVerdict::Failed);
    assert_eq!(
        f2.reuse_stats.vc_replayed_alethe, 0,
        "failed VC MUST NEVER be replayed"
    );
    assert_eq!(f2.reuse_stats.vc_replayed_smt_trusted, 0);
    assert!(f2.reuse_stats.vc_fresh_solves >= 1);

    // 1b. Vacuous `requires` MUST NOT be cached either!
    let vac_cache = SessionProofCache::new();
    let vac_src = r#"
#spec target_a {
    requires x > 5 && x < 2
    ensures result > 0
}
"#;
    let vac_ast = parse_zil(vac_src);
    let v1 = prove_module_with_cache(
        "g11_vac",
        &verified,
        &vac_ast,
        vac_src,
        &[],
        &opts,
        Some(&vac_cache),
    );
    assert_eq!(v1.verdict(), ProveVerdict::Failed);
    assert_eq!(
        vac_cache.vc_count(),
        0,
        "vacuous VC MUST NEVER be stored in cache"
    );
    assert_eq!(
        vac_cache.premise_count(),
        0,
        "unsatisfiable premise MUST NEVER be cached"
    );
    let v2 = prove_module_with_cache(
        "g11_vac",
        &verified,
        &vac_ast,
        vac_src,
        &[],
        &opts,
        Some(&vac_cache),
    );
    assert_eq!(v2.verdict(), ProveVerdict::Failed);
    assert_eq!(v2.reuse_stats.vc_replayed_alethe, 0);
    assert_eq!(v2.reuse_stats.vc_replayed_smt_trusted, 0);
    assert!(v2.reuse_stats.vc_fresh_solves >= 1);

    // 2. Uncovered / Unsupported obligation (e.g. `#spec target_a { decreases x }` or `#inv`):
    //    MUST report `Incomplete`, `vc_uncovered >= 1`, `ProofOrigin::Uncovered`, and never cache!
    let uncov_cache = SessionProofCache::new();
    let uncov_src = r#"
#spec target_a {
    decreases x
}
"#;
    let uncov_ast = parse_zil(uncov_src);
    let u1 = prove_module_with_cache(
        "g11_uncov",
        &verified,
        &uncov_ast,
        uncov_src,
        &[],
        &opts,
        Some(&uncov_cache),
    );
    assert_eq!(u1.verdict(), ProveVerdict::Incomplete);
    assert!(
        u1.reuse_stats.vc_uncovered >= 1,
        "uncovered obligation must increment vc_uncovered, got {:?}",
        u1.reuse_stats
    );
    assert!(
        u1.observed_goals
            .iter()
            .any(|g| g.origin == ProofOrigin::Uncovered),
        "uncovered obligation must emit ProofOrigin::Uncovered"
    );
    assert!(u1.trust_ledger.obligations.iter().any(|o| matches!(
        o.status,
        ObligationStatus::Unproved | ObligationStatus::Unsupported
    )));
    assert_eq!(uncov_cache.vc_count(), 0);
}

// ============================================================================
// Adversarial Defense-in-Depth Gates (1b, 7b, 8b)
// ============================================================================

#[test]
fn gate1b_non_inlined_callee_body_edit_cutoff_and_span_independence() {
    // Build `provider(x: i64) -> i64` that yields (so it is NOT pure-inlined!) and returns `x + delta`,
    // plus `consumer(y: i64) -> i64` that calls `provider(y)` and returns `y + 5`.
    // Editing `provider`'s private body (`delta = 1 -> delta = 2`) while keeping `provider`'s `#spec`
    // contract identical MUST re-prove `provider` fresh while `consumer` REPLAYS (`is_contract_only == true`)!
    let mk_pair = |provider_delta: i64| -> VerifiedModule {
        let mut tys = TyTable::new();
        let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));
        let ty_unit = tys.intern(TyKind::Unit);
        let sp = dummy_span();

        let provider = Function {
            name: "provider".to_owned(),
            sig: FnSig {
                params: vec![ty_i64],
                result: ty_i64,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("x".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_unit,
                        name: None,
                    },
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("out".to_owned()),
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: ty_i64,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![
                    Block {
                        instructions: vec![Instruction {
                            kind: InstructionKind::StorageLive(Local(1)),
                            span: sp,
                        }],
                        terminator: Terminator::Call {
                            callee: Callee::Intrinsic(IntrinsicOp::YieldNow),
                            args: Vec::new(),
                            dest: Place::local(Local(1)),
                            target: BlockId(1),
                            cancel: None,
                        },
                        terminator_span: sp,
                    },
                    Block {
                        instructions: vec![
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(2)),
                                span: sp,
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(2)),
                                    value: Rvalue::Binary {
                                        op: BinOp::Add,
                                        lhs: Operand::Copy(Place::local(Local(0))),
                                        rhs: Operand::Const(ConstValue::Int {
                                            ty: IntTy::I64,
                                            bits: provider_delta as u128,
                                        }),
                                    },
                                },
                                span: sp,
                            },
                        ],
                        terminator: Terminator::Return {
                            value: Operand::Copy(Place::local(Local(2))),
                        },
                        terminator_span: sp,
                    },
                ],
            },
        };

        let consumer = Function {
            name: "consumer".to_owned(),
            sig: FnSig {
                params: vec![ty_i64],
                result: ty_i64,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("y".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("tmp".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("out".to_owned()),
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: ty_i64,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![
                    Block {
                        instructions: vec![Instruction {
                            kind: InstructionKind::StorageLive(Local(1)),
                            span: sp,
                        }],
                        terminator: Terminator::Call {
                            callee: Callee::Direct(FnId(0)),
                            args: vec![Operand::Copy(Place::local(Local(0)))],
                            dest: Place::local(Local(1)),
                            target: BlockId(1),
                            cancel: None,
                        },
                        terminator_span: sp,
                    },
                    Block {
                        instructions: vec![
                            Instruction {
                                kind: InstructionKind::StorageLive(Local(2)),
                                span: sp,
                            },
                            Instruction {
                                kind: InstructionKind::Assign {
                                    dest: Place::local(Local(2)),
                                    value: Rvalue::Binary {
                                        op: BinOp::Add,
                                        lhs: Operand::Copy(Place::local(Local(0))),
                                        rhs: Operand::Const(ConstValue::Int {
                                            ty: IntTy::I64,
                                            bits: 5,
                                        }),
                                    },
                                },
                                span: sp,
                            },
                        ],
                        terminator: Terminator::Return {
                            value: Operand::Copy(Place::local(Local(2))),
                        },
                        terminator_span: sp,
                    },
                ],
            },
        };

        verify_ir(IrModule {
            tys,
            functions: vec![provider, consumer],
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        })
    };

    let cache = SessionProofCache::new();
    let opts = strict_cvc5_opts();
    let src_v1 = r#"
#spec provider {
    requires x >= 0
    ensures result > 0
}
#spec consumer {
    requires y >= 0
    ensures result > 4
}
"#;
    let ast_v1 = parse_zil(src_v1);
    let v1 = mk_pair(1);
    let r1 = prove_module_with_cache("g1b", &v1, &ast_v1, src_v1, &[], &opts, Some(&cache));
    assert_eq!(r1.verdict(), ProveVerdict::Proved);

    let consumer_goal = r1
        .observed_goals
        .iter()
        .find(|g| g.owner_def == "consumer")
        .expect("consumer goal");
    assert!(
        consumer_goal
            .deps
            .iter()
            .any(|d| d.producer_name == "fn_contract::provider" && d.is_contract_only),
        "consumer must record contract-only edge on non-inlined provider: {:?}",
        consumer_goal.deps
    );

    // Edit ONLY provider's private body (`delta: 1 -> 2`) AND insert 20 comment lines shifting spans!
    let src_v2 = format!("{}{}", "// padding comment line\n".repeat(20), src_v1);
    let ast_v2 = parse_zil(&src_v2);
    let v2 = mk_pair(2);
    let r2 = prove_module_with_cache("g1b", &v2, &ast_v2, &src_v2, &[], &opts, Some(&cache));
    assert_eq!(r2.verdict(), ProveVerdict::Proved);

    let prov_rec = r2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("provider"))
        .expect("provider record");
    let cons_rec = r2
        .trust_ledger
        .smt_checked_proofs
        .iter()
        .find(|r| r.obligation.contains("consumer"))
        .expect("consumer record");
    assert_eq!(
        prov_rec.origin,
        ProofOrigin::Fresh,
        "edited provider body must solve fresh"
    );
    assert_eq!(
        cons_rec.origin,
        ProofOrigin::Replayed,
        "consumer with unchanged provider contract + shifted spans MUST replay!"
    );
}

#[test]
fn gate7b_cross_solver_and_version_upgrade_and_expected_asserts_tamper_rejected() {
    let verified = mk_two_target_verified();
    let src = r#"
#spec target_a {
    requires x >= 0
    ensures result > 0
}
"#;
    let ast = parse_zil(src);
    let cache = SessionProofCache::new();

    // 1. Non-strict Z3 populates `SmtTrusted { solver: Z3, ... }`.
    let z3_opts = ProveOptions {
        solver: SmtSolver::Z3,
        strict: false,
        ..ProveOptions::default()
    };
    let r_z3 = prove_module_with_cache("g7b", &verified, &ast, src, &[], &z3_opts, Some(&cache));
    assert_eq!(r_z3.verdict(), ProveVerdict::Proved);

    // 2. Non-strict Cvc5 MUST NOT reuse Z3's `SmtTrusted` entry!
    let cvc5_nonstrict = ProveOptions {
        solver: SmtSolver::Cvc5,
        strict: false,
        ..ProveOptions::default()
    };
    let r_cvc5 = prove_module_with_cache(
        "g7b",
        &verified,
        &ast,
        src,
        &[],
        &cvc5_nonstrict,
        Some(&cache),
    );
    assert_eq!(r_cvc5.verdict(), ProveVerdict::Proved);
    assert_eq!(
        r_cvc5.reuse_stats.vc_replayed_smt_trusted, 0,
        "Cvc5 must NOT accept Z3 SmtTrusted entry"
    );
    assert!(r_cvc5.reuse_stats.vc_fresh_solves >= 1);

    // 3. Simulate a solver binary upgrade by altering cached `solver_version`: MUST NOT replay!
    for key in cache.vc_keys() {
        if let Some((
            CachedProofArtifact::SmtTrusted {
                solver, vacuity, ..
            },
            _,
        )) = cache.get_vc(key)
        {
            cache.replace_vc_artifact(
                key,
                CachedProofArtifact::SmtTrusted {
                    solver,
                    solver_version: "old-solver-0.0.1".to_owned(),
                    vacuity,
                },
            );
        }
    }
    let r_upgraded = prove_module_with_cache(
        "g7b",
        &verified,
        &ast,
        src,
        &[],
        &cvc5_nonstrict,
        Some(&cache),
    );
    assert_eq!(r_upgraded.verdict(), ProveVerdict::Proved);
    assert_eq!(
        r_upgraded.reuse_stats.vc_replayed_smt_trusted, 0,
        "stale solver_version MUST NOT replay"
    );
    assert!(r_upgraded.reuse_stats.vc_fresh_solves >= 1);

    // 4. Populate strict Alethe, then tamper ONLY `expected_asserts_fp` (leaving valid proof text!):
    //    MUST trigger `vc_replay_rejections >= 1` and fall back cleanly to fresh cvc5!
    let strict_opts = strict_cvc5_opts();
    let _ = prove_module_with_cache("g7b", &verified, &ast, src, &[], &strict_opts, Some(&cache));
    for key in cache.vc_keys() {
        if let Some((
            CachedProofArtifact::AletheProof {
                proof_text,
                retried_no_arith_rewrite,
                ..
            },
            _,
        )) = cache.get_vc(key)
        {
            cache.replace_vc_artifact(
                key,
                CachedProofArtifact::AletheProof {
                    proof_text,
                    expected_asserts_fp: zil_base::Fingerprint::of(b"wrong-asserts"),
                    retried_no_arith_rewrite,
                },
            );
        }
    }
    let r_fp_tamper =
        prove_module_with_cache("g7b", &verified, &ast, src, &[], &strict_opts, Some(&cache));
    assert_eq!(r_fp_tamper.verdict(), ProveVerdict::Proved);
    assert!(r_fp_tamper.reuse_stats.vc_replay_rejections >= 1);
    assert!(r_fp_tamper.reuse_stats.vc_fresh_solves >= 1);
}

#[test]
fn gate8b_untrusted_cache_forged_smt_trusted_and_premise_sat_are_rejected() {
    use zil_base::Fingerprint;
    use zil_prove::{
        LeanProofReceipt, ProofCacheKey, ProofGoalKey, SmtVc, VacuityStatus, check_vc_with_cache,
    };

    /// Adversarial cross-process cache (`in_memory_trusted = false`) that lies about BOTH
    /// `get_premise_sat` (always claims `Satisfiable`) AND `get_vc` (returns forged `SmtTrusted`).
    struct AdversarialUntrustedCache;

    impl ProofReuseCache for AdversarialUntrustedCache {
        fn get_vc(&self, _key: ProofCacheKey) -> Option<(CachedProofArtifact, bool)> {
            Some((
                CachedProofArtifact::SmtTrusted {
                    solver: SmtSolver::Z3,
                    solver_version: live_solver_version(SmtSolver::Z3).to_owned(),
                    vacuity: VacuityStatus::Satisfiable,
                },
                false, // NOT in-memory trusted!
            ))
        }
        fn put_vc(&self, _key: ProofCacheKey, _artifact: CachedProofArtifact) {}
        fn evict_vc(&self, _key: ProofCacheKey) {}
        fn get_premise_sat(&self, _premise_key: Fingerprint) -> Option<VacuityStatus> {
            Some(VacuityStatus::Satisfiable)
        }
        fn put_premise_sat(&self, _premise_key: Fingerprint, _status: VacuityStatus) {}
        fn get_lean(&self, _key: Fingerprint) -> Option<LeanProofReceipt> {
            None
        }
        fn put_lean(&self, _key: Fingerprint, _receipt: LeanProofReceipt) {}
        fn evict_lean(&self, _key: Fingerprint) {}
    }

    let goal = ProofGoalKey {
        owner_def: "adv".to_owned(),
        program_point: "pt".to_owned(),
        obligation_kind: "ensures".to_owned(),
        path_id: "0".to_owned(),
        exit_phase: "body".to_owned(),
    };

    // 1. Vacuous VC: even though `AdversarialUntrustedCache` lies that `SAT(H)` holds and returns
    //    `SmtTrusted`, `check_vc_with_cache` MUST ignore `get_premise_sat` when `in_memory_trusted == false`
    //    and catch the vacuity LIVE!
    let vac_vc = SmtVc {
        name: "adv_vac".to_owned(),
        logic: "QF_LIA".to_owned(),
        declarations: vec!["(declare-const x Int)".to_owned()],
        hypotheses: vec!["(> x 10)".to_owned(), "(< x 5)".to_owned()],
        conclusion: "false".to_owned(),
        allow_vacuous: false,
    };
    let mut st1 = ProofReuseStats::default();
    let (res_vac, origin_vac) = check_vc_with_cache(
        &vac_vc,
        &goal,
        Fingerprint::of(b"dep"),
        64,
        SmtSolver::Z3,
        false,
        Some(&AdversarialUntrustedCache),
        Some(&mut st1),
    );
    assert_eq!(res_vac.vacuity, VacuityStatus::Vacuous);
    assert!(!res_vac.is_proved(false));
    assert_eq!(origin_vac, ProofOrigin::Fresh);

    // 2. False VC with satisfiable premises: `AdversarialUntrustedCache` returns `(SmtTrusted, false)`,
    //    which MUST be rejected (`vc_replay_rejections >= 1`) and refuted LIVE!
    let false_vc = SmtVc {
        name: "adv_false".to_owned(),
        logic: "QF_LIA".to_owned(),
        declarations: vec!["(declare-const x Int)".to_owned()],
        hypotheses: vec!["(>= x 0)".to_owned()],
        conclusion: "(< x 0)".to_owned(),
        allow_vacuous: false,
    };
    let mut st2 = ProofReuseStats::default();
    let (res_false, origin_false) = check_vc_with_cache(
        &false_vc,
        &goal,
        Fingerprint::of(b"dep"),
        64,
        SmtSolver::Z3,
        false,
        Some(&AdversarialUntrustedCache),
        Some(&mut st2),
    );
    assert!(
        !res_false.is_proved(false),
        "forged untrusted SmtTrusted MUST NOT prove false VC!"
    );
    assert_eq!(origin_false, ProofOrigin::Fresh);
    assert!(st2.vc_replay_rejections >= 1);
    assert_eq!(st2.vc_replayed_smt_trusted, 0);
}
