//! Independent checker (`zil-check`) forged Body IR and forged certificate
//! rejection tests for scope safety laws and receiver field contracts:
//! 1. Forged `BlockInvariant.neq` claiming `i != j` without a proving guard
//! 2. Forged `with self{stats~}` (`ReceiverFieldsBounded`) whose Body IR writes `self.items`
//! 3. Forged `InstructionKind::Swap` with ancestor/descendant overlap (`swap(w, w.inner)`)
//! 4. Forged `InstructionKind::Swap` smuggling a local borrow through an external `&mut &i32`

use zil_base::Span;
use zil_check::{CheckBudget, check_module};
use zil_ir::body::{
    Block, BlockId, BlockInvariant, Body, Callee, Certificate, FieldIdx, FnId, FnRole, FnSig,
    Function, FunctionCertificate, Instruction, InstructionKind, IntTy, IntrinsicOp, Local,
    LocalDecl, Module, Mutability, NeqClaim, OpaqueTy, Operand, ParamEnv, Place, PlaceRoot,
    Projection, PtrScopeClaim, Region, ResumeMode, Rvalue, ScopeAddr, ScopeIdentity,
    StateContractClause, Terminator, TyKind, TyTable,
};
use zil_solve::{Budget as SolveBudget, solve_module};

#[test]
fn forged_neq_claim_in_certificate_is_rejected_by_checker() {
    // Program has a join block (via an unrelated `if flag`) followed by two
    // mutable borrows `arr[i]~` and `arr[j]~` WITHOUT any `i != j` guard.
    let src = r#"
fn unguarded(arr: [i32; 4]~, i: usize, j: usize, flag: bool) -> i32 {
    var k: i32 = 0;
    if flag {
        k = 1;
    } else {
        k = 2;
    }
    let a: i32~ = arr[i]~;
    let b: i32~ = arr[j]~;
    a.* = k;
    b.* = k + 1;
    return a.* + b.*;
}
"#;
    let lowered = zil_typeck::lower_source("forged_neq.zil", src).expect("lowers");
    // Solver must reject it.
    assert!(
        solve_module(&lowered.module, SolveBudget { steps: 100_000 }).is_err(),
        "solver must reject unguarded arr[i]~/arr[j]~"
    );

    // Now build a valid certificate from a guarded copy, then forge `NeqClaim { left: i, right: j }`
    // onto every join-block invariant of the unguarded module and hand it to `zil-check`.
    let guarded_src = r#"
fn guarded(arr: [i32; 4]~, i: usize, j: usize, flag: bool) -> i32 {
    var k: i32 = 0;
    if flag {
        k = 1;
    } else {
        k = 2;
    }
    if i != j {
        let a: i32~ = arr[i]~;
        let b: i32~ = arr[j]~;
        a.* = k;
        b.* = k + 1;
        return a.* + b.*;
    }
    return 0;
}
"#;
    let guarded = zil_typeck::lower_source("guarded_neq.zil", guarded_src).expect("lowers");
    let _guarded_cert = solve_module(&guarded.module, SolveBudget { steps: 100_000 })
        .expect("guarded version must solve");

    let f = &lowered.module.functions[0];
    let preds = f.body.predecessors();
    let mut forged_invs = Vec::new();
    for (bi, ps) in preds.iter().enumerate() {
        if ps.len() > 1 {
            forged_invs.push(BlockInvariant {
                block: BlockId::from_index(bi),
                init: Vec::new(),
                variants: Vec::new(),
                tags: Vec::new(),
                flags: Vec::new(),
                loans: Vec::new(),
                neq: vec![NeqClaim {
                    left: Local(1),
                    right: Local(2),
                }],
                scope_owners: Vec::new(),
                ptr_scopes: Vec::new(),
                field_ptr_scopes: Vec::new(),
                empty_containers: Vec::new(),
                live_scopes: Vec::new(),
                merge_parents: Vec::new(),
                lin_facts: Vec::new(),
                loan_idx_fresh: Vec::new(),
            });
        }
    }
    assert!(!forged_invs.is_empty(), "expected at least one join block");
    let forged_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: forged_invs,
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(lowered.module, &forged_cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject forged NeqClaim at join block");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("EdgeNotCovered") || msg.contains("LoanConflict") || msg.contains("Violation"),
        "expected EdgeNotCovered/LoanConflict, got: {msg}"
    );
}

#[test]
fn forged_receiver_field_contract_violated_by_body_is_rejected_by_checker() {
    let src = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
}
impl Counter {
    pub fn bump(self: Self~) {
        self.items = self.items + 1;
    }
}
fn main() -> i32 {
    var c = Counter { items: 1, stats: 2 };
    c.bump();
    return c.items;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_recv_contract.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");

    // Forge `with self{stats~}` (FieldIdx(1)) onto `bump`, whose body actually mutates `items` (FieldIdx(0))!
    let bump = lowered
        .module
        .functions
        .iter_mut()
        .find(|f| f.name.ends_with("::bump"))
        .expect("bump method");
    bump.sig.state_contracts.clear();
    bump.sig
        .state_contracts
        .push(StateContractClause::ReceiverFieldsBounded);
    bump.sig
        .state_contracts
        .push(StateContractClause::ReceiverFieldAccess {
            field: FieldIdx(1),
            write: true,
        });

    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject forged with-self contract violated by IR body");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("receiver field contract"),
        "expected receiver field contract error, got: {msg}"
    );
}

#[test]
fn forged_swap_escaping_local_borrow_is_rejected_by_checker() {
    // Smuggling a local borrow out through an external `&mut &i32` via `Swap`
    // must be rejected independently by `zil-check`.
    let mut tys = TyTable::new();
    let unit_ty = tys.intern(TyKind::Unit);
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let ref_i32 = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: i32_ty,
    });
    let mut_ref_ref_i32 = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: ref_i32,
    });

    // Function: `fn smuggle(ext: &mut &i32)` creates `local = 42`, `r = &local`,
    // then executes `Swap { left: *ext, right: r }` — smuggling local borrow `&local` out into `*ext`!
    let body = Body {
        param_count: 1,
        locals: vec![
            LocalDecl {
                ty: mut_ref_ref_i32,
                name: Some("ext".into()),
            },
            LocalDecl {
                ty: i32_ty,
                name: Some("local".into()),
            },
            LocalDecl {
                ty: ref_i32,
                name: Some("r".into()),
            },
        ],
        captures: Vec::new(),
        closure: None,
        result: unit_ty,
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![Block {
            instructions: vec![
                Instruction {
                    kind: InstructionKind::StorageLive(Local(1)),
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::Assign {
                        dest: Place::local(Local(1)),
                        value: Rvalue::Use(Operand::Const(zil_ir::body::ConstValue::Int {
                            ty: IntTy::I32,
                            bits: 42,
                        })),
                    },
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::StorageLive(Local(2)),
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::Assign {
                        dest: Place::local(Local(2)),
                        value: Rvalue::Ref {
                            region: Region::Static,
                            mutability: Mutability::Shared,
                            place: Place::local(Local(1)),
                        },
                    },
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::Swap {
                        left: Place {
                            root: PlaceRoot::Local(Local(0)),
                            projections: vec![Projection::Deref],
                        },
                        right: Place::local(Local(2)),
                    },
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::StorageDead(Local(2)),
                    span: Span::default(),
                },
                Instruction {
                    kind: InstructionKind::StorageDead(Local(1)),
                    span: Span::default(),
                },
            ],
            terminator: Terminator::Return {
                value: Operand::Const(zil_ir::body::ConstValue::Unit),
            },
            terminator_span: Span::default(),
        }],
    };
    let func = Function {
        name: "smuggle_via_swap".into(),
        sig: FnSig {
            params: vec![mut_ref_ref_i32],
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body,
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![func],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let empty_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(module, &empty_cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject smuggling local borrow out through Swap");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("EscapingLocalBorrow") || msg.contains("LoanConflict"),
        "expected EscapingLocalBorrow, got: {msg}"
    );
}

#[test]
fn forged_swap_deref_after_index_may_overlap_is_rejected_by_checker() {
    let mut tys2 = TyTable::new();
    let unit2 = tys2.intern(TyKind::Unit);
    let i32_2 = tys2.intern(TyKind::Int(IntTy::I32));
    let usize2 = tys2.intern(TyKind::Int(IntTy::Usize));
    let mut_i32_2 = tys2.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: i32_2,
    });
    let arr_refs = tys2.intern(TyKind::Array {
        element: mut_i32_2,
        length: 2,
    });
    let ref_arr_refs = tys2.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: arr_refs,
    });
    let body2 = Body {
        param_count: 3,
        locals: vec![
            LocalDecl {
                ty: ref_arr_refs,
                name: Some("v".into()),
            },
            LocalDecl {
                ty: usize2,
                name: Some("i".into()),
            },
            LocalDecl {
                ty: usize2,
                name: Some("j".into()),
            },
        ],
        captures: Vec::new(),
        closure: None,
        result: unit2,
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![Block {
            instructions: vec![Instruction {
                kind: InstructionKind::Swap {
                    left: Place {
                        root: PlaceRoot::Local(Local(0)),
                        projections: vec![
                            Projection::Deref,
                            Projection::Index(Local(1)),
                            Projection::Deref,
                        ],
                    },
                    right: Place {
                        root: PlaceRoot::Local(Local(0)),
                        projections: vec![
                            Projection::Deref,
                            Projection::Index(Local(2)),
                            Projection::Deref,
                        ],
                    },
                },
                span: Span::default(),
            }],
            terminator: Terminator::Return {
                value: Operand::Const(zil_ir::body::ConstValue::Unit),
            },
            terminator_span: Span::default(),
        }],
    };
    let func2 = Function {
        name: "swap_deref_after_index".into(),
        sig: FnSig {
            params: vec![ref_arr_refs, usize2, usize2],
            result: unit2,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: body2,
    };
    let module2 = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys: tys2,
        functions: vec![func2],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let cert2 = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(module2, &cert2, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject Swap with Deref after Index (MayOverlap)");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("LoanConflict"),
        "expected LoanConflict, got: {msg}"
    );
}

#[test]
fn forged_compact_deref_wrong_arena_is_rejected_by_checker() {
    // Forged Body IR: allocates `p: i32@` inside compact `u32` `arena_a`,
    // then dereferences `p` using `Projection::CompactDeref(arena_b)` (wrong arena).
    // `zil-check` must reject independently without trusting any certificate.
    let mut tys = TyTable::new();
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let arena_ty = tys.intern(TyKind::Opaque(OpaqueTy::ScopeArena {
        addr: ScopeAddr::U32,
    }));
    let mut_arena_ref = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: arena_ty,
    });
    let ptr_ty = tys.intern(TyKind::ScopePtr {
        region: Region::Static,
        pointee: i32_ty,
        addr: ScopeAddr::U32,
    });

    let body = Body {
        param_count: 0,
        locals: vec![
            LocalDecl {
                ty: arena_ty,
                name: Some("arena_a".into()),
            },
            LocalDecl {
                ty: arena_ty,
                name: Some("arena_b".into()),
            },
            LocalDecl {
                ty: mut_arena_ref,
                name: Some("ra".into()),
            },
            LocalDecl {
                ty: ptr_ty,
                name: Some("p".into()),
            },
            LocalDecl {
                ty: i32_ty,
                name: Some("out".into()),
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
                    kind: InstructionKind::StorageLive(Local(0)),
                    span: Span::default(),
                }],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaNew {
                        addr: ScopeAddr::U32,
                    }),
                    args: Vec::new(),
                    dest: Place::local(Local(0)),
                    target: BlockId(1),
                    cancel: None,
                },
                terminator_span: Span::default(),
            },
            Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::StorageLive(Local(1)),
                    span: Span::default(),
                }],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaNew {
                        addr: ScopeAddr::U32,
                    }),
                    args: Vec::new(),
                    dest: Place::local(Local(1)),
                    target: BlockId(2),
                    cancel: None,
                },
                terminator_span: Span::default(),
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(2)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(2)),
                            value: Rvalue::Ref {
                                region: Region::Static,
                                mutability: Mutability::Exclusive,
                                place: Place::local(Local(0)),
                            },
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(3)),
                        span: Span::default(),
                    },
                ],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::ScopePlace {
                        addr: ScopeAddr::U32,
                    }),
                    args: vec![
                        Operand::Move(Place::local(Local(2))),
                        Operand::Const(zil_ir::body::ConstValue::Int {
                            ty: IntTy::I32,
                            bits: 7,
                        }),
                    ],
                    dest: Place::local(Local(3)),
                    target: BlockId(3),
                    cancel: None,
                },
                terminator_span: Span::default(),
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(2)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(4)),
                        span: Span::default(),
                    },
                    // Forged deref: `p` belongs to `arena_a` (Local(0)), but uses `CompactDeref(Local(1))` (`arena_b`)!
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(4)),
                            value: Rvalue::Use(Operand::Copy(Place {
                                root: PlaceRoot::Local(Local(3)),
                                projections: vec![Projection::CompactDeref(Local(1))],
                            })),
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(3)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(1)),
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(1)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(0)),
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(0)),
                        span: Span::default(),
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Move(Place::local(Local(4))),
                },
                terminator_span: Span::default(),
            },
        ],
    };
    let func = Function {
        name: "forged_wrong_compact_arena".into(),
        sig: FnSig {
            params: Vec::new(),
            result: i32_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body,
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![func],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject CompactDeref using a mismatched arena");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("Violation")
            || msg.contains("Constraint")
            || msg.contains("EscapingLocalBorrow"),
        "expected scope mismatch rejection, got: {msg}"
    );
}

#[test]
fn forged_ptr_scope_claim_after_arena_drop_is_rejected_by_checker() {
    // Program drops a block scope `blk` while `escaped` holds a pointer into `blk`,
    // then joins via an `if flag` before dereferencing `escaped`.
    // Solver must reject it, AND forging a join-block `BlockInvariant` claiming the dropped
    // scope is still live and `escaped` points to it must be rejected by `zil-check`.
    let src = r#"
struct Node {
    val: i32,
}

fn bad_after_join(flag: bool) -> i32 {
    var escaped: Node@? = Option.None;
    blk: {
        let n = Node { val: 7 }@blk;
        escaped = Option.Some(n);
    }
    var k: i32 = 0;
    if flag {
        k = 1;
    } else {
        k = 2;
    }
    escaped match {
        Option.Some(h) => { return h.val + k; }
        Option.None() => { return k; }
    };
}
"#;
    let lowered = zil_typeck::lower_source("forged_scope_live.zil", src).expect("lowers");
    assert!(
        solve_module(&lowered.module, SolveBudget { steps: 100_000 }).is_err(),
        "solver must reject escaping block scope pointer"
    );

    let f = &lowered.module.functions[0];
    let preds = f.body.predecessors();
    let forged_scope = ScopeIdentity::Instance(zil_ir::body::OpLocation {
        block: BlockId(0),
        instruction: None,
    });
    let mut forged_invs = Vec::new();
    for (bi, ps) in preds.iter().enumerate() {
        if ps.len() > 1 {
            forged_invs.push(BlockInvariant {
                block: BlockId::from_index(bi),
                init: Vec::new(),
                variants: Vec::new(),
                tags: Vec::new(),
                flags: Vec::new(),
                loans: Vec::new(),
                neq: Vec::new(),
                scope_owners: Vec::new(),
                ptr_scopes: vec![PtrScopeClaim {
                    holder: Local(1),
                    identity: forged_scope,
                }],
                field_ptr_scopes: Vec::new(),
                empty_containers: Vec::new(),
                live_scopes: vec![forged_scope],
                merge_parents: Vec::new(),
                lin_facts: Vec::new(),
                loan_idx_fresh: Vec::new(),
            });
        }
    }
    assert!(!forged_invs.is_empty(), "expected at least one join block");
    let forged_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: forged_invs,
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(lowered.module, &forged_cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject forged post-drop live_scopes / ptr_scopes claims");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("EdgeNotCovered")
            || msg.contains("EscapingLocalBorrow")
            || msg.contains("Violation"),
        "expected EdgeNotCovered/EscapingLocalBorrow, got: {msg}"
    );
}

#[test]
fn forged_linear_drop_is_rejected_by_checker() {
    use zil_ir::body::{AdtDef, AdtKind, AggregateKind, ConstValue, FieldDef, VariantDef};

    let mut tys = TyTable::new();
    let unit_ty = tys.intern(TyKind::Unit);
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let txn_adt = tys.add_adt(AdtDef {
        name: "Txn".into(),
        kind: AdtKind::Record,
        type_params: 0,
        region_params: 0,
        user_drop: false,
        is_linear: true,
        not_send: false,
        not_share: false,
        scope_addr: None,
        variants: vec![VariantDef {
            name: "Txn".into(),
            fields: vec![FieldDef {
                name: "id".into(),
                ty: i32_ty,
                self_pool_field: None,
            }],
        }],
        min_align: None,
    });
    let empty_args = tys.intern_args(zil_ir::body::GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });
    let txn_ty = tys.intern(TyKind::Adt {
        adt: txn_adt,
        args: empty_args,
    });

    // FnId(0): forged main that drops a linear value on a normal exit path.
    let main_fn = Function {
        name: "forged_linear_drop".into(),
        sig: FnSig {
            params: Vec::new(),
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 0,
            locals: vec![LocalDecl {
                ty: txn_ty,
                name: Some("t".into()),
            }],
            captures: Vec::new(),
            closure: None,
            result: unit_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(0)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(0)),
                            value: Rvalue::Aggregate {
                                kind: AggregateKind::Adt {
                                    adt: txn_adt,
                                    variant: zil_ir::body::VariantIdx(0),
                                    args: empty_args,
                                },
                                operands: vec![Operand::Const(ConstValue::Int {
                                    ty: IntTy::I32,
                                    bits: 1,
                                })],
                            },
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(0)),
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(0)),
                        span: Span::default(),
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Unit),
                },
                terminator_span: Span::default(),
            }],
        },
    };
    let abandon_fn = Function {
        name: "Txn::abandon".into(),
        sig: FnSig {
            params: vec![txn_ty],
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Abandon(txn_adt),
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 1,
            locals: vec![LocalDecl {
                ty: txn_ty,
                name: Some("self".into()),
            }],
            captures: Vec::new(),
            closure: None,
            result: unit_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: Vec::new(),
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Unit),
                },
                terminator_span: Span::default(),
            }],
        },
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![main_fn, abandon_fn],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let cert = Certificate {
        functions: vec![
            FunctionCertificate {
                function: FnId(0),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            },
            FunctionCertificate {
                function: FnId(1),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            },
        ],
    };
    let err = check_module(module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject Drop on a linear value");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("linear value cannot be dropped"),
        "expected linear drop rejection, got: {msg}"
    );
}

#[test]
fn forged_linear_abandon_on_normal_return_is_rejected_by_checker() {
    use zil_ir::body::{AdtDef, AdtKind, AggregateKind, ConstValue, FieldDef, VariantDef};

    let mut tys = TyTable::new();
    let unit_ty = tys.intern(TyKind::Unit);
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let txn_adt = tys.add_adt(AdtDef {
        name: "Txn".into(),
        kind: AdtKind::Record,
        type_params: 0,
        region_params: 0,
        user_drop: false,
        is_linear: true,
        not_send: false,
        not_share: false,
        scope_addr: None,
        variants: vec![VariantDef {
            name: "Txn".into(),
            fields: vec![FieldDef {
                name: "id".into(),
                ty: i32_ty,
                self_pool_field: None,
            }],
        }],
        min_align: None,
    });
    let empty_args = tys.intern_args(zil_ir::body::GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });
    let txn_ty = tys.intern(TyKind::Adt {
        adt: txn_adt,
        args: empty_args,
    });

    // FnId(0): forged main that uses InstructionKind::Abandon on a normal Return(()) path!
    let main_fn = Function {
        name: "forged_linear_abandon_normal".into(),
        sig: FnSig {
            params: Vec::new(),
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 0,
            locals: vec![LocalDecl {
                ty: txn_ty,
                name: Some("t".into()),
            }],
            captures: Vec::new(),
            closure: None,
            result: unit_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(0)),
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(0)),
                            value: Rvalue::Aggregate {
                                kind: AggregateKind::Adt {
                                    adt: txn_adt,
                                    variant: zil_ir::body::VariantIdx(0),
                                    args: empty_args,
                                },
                                operands: vec![Operand::Const(ConstValue::Int {
                                    ty: IntTy::I32,
                                    bits: 1,
                                })],
                            },
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::Abandon {
                            place: Place::local(Local(0)),
                        },
                        span: Span::default(),
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(0)),
                        span: Span::default(),
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Unit),
                },
                terminator_span: Span::default(),
            }],
        },
    };
    let abandon_fn = Function {
        name: "Txn::abandon".into(),
        sig: FnSig {
            params: vec![txn_ty],
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Abandon(txn_adt),
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 1,
            locals: vec![LocalDecl {
                ty: txn_ty,
                name: Some("self".into()),
            }],
            captures: Vec::new(),
            closure: None,
            result: unit_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: Vec::new(),
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Unit),
                },
                terminator_span: Span::default(),
            }],
        },
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![main_fn, abandon_fn],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let cert = Certificate {
        functions: vec![
            FunctionCertificate {
                function: FnId(0),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            },
            FunctionCertificate {
                function: FnId(1),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            },
        ],
    };
    let err = check_module(module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject Abandon on a normal exit path");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("linear abandon instruction on normal exit path"),
        "expected normal-path abandon rejection, got: {msg}"
    );
}

#[test]
fn forged_merge_commit_wrong_parent_is_rejected_by_checker() {
    use zil_ir::body::ConstValue;

    let mut tys = TyTable::new();
    let unit_ty = tys.intern(TyKind::Unit);
    let _usize_ty = tys.intern(TyKind::Int(IntTy::Usize));
    let arena_ty = tys.intern(TyKind::Opaque(OpaqueTy::ScopeArena {
        addr: ScopeAddr::Native,
    }));
    let arena_ref_ty = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: arena_ty,
    });

    // Locals: 0=a, 1=b, 2=ref_a, 3=lane, 4=ref_b, 5=res
    let func = Function {
        name: "forged_merge_wrong_parent".into(),
        sig: FnSig {
            params: Vec::new(),
            result: unit_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        },
        body: Body {
            param_count: 0,
            locals: vec![
                LocalDecl {
                    ty: arena_ty,
                    name: Some("a".into()),
                },
                LocalDecl {
                    ty: arena_ty,
                    name: Some("b".into()),
                },
                LocalDecl {
                    ty: arena_ref_ty,
                    name: Some("ref_a".into()),
                },
                LocalDecl {
                    ty: arena_ty,
                    name: Some("lane".into()),
                },
                LocalDecl {
                    ty: arena_ref_ty,
                    name: Some("ref_b".into()),
                },
                LocalDecl {
                    ty: unit_ty,
                    name: Some("res".into()),
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: unit_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                // bb0: a = ScopeArenaNew(0)
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::StorageLive(Local(0)),
                        span: Span::default(),
                    }],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::Native,
                        }),
                        args: vec![Operand::Const(ConstValue::Int {
                            ty: IntTy::Usize,
                            bits: 0,
                        })],
                        dest: Place::local(Local(0)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: Span::default(),
                },
                // bb1: b = ScopeArenaNew(0)
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::StorageLive(Local(1)),
                        span: Span::default(),
                    }],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::Native,
                        }),
                        args: vec![Operand::Const(ConstValue::Int {
                            ty: IntTy::Usize,
                            bits: 0,
                        })],
                        dest: Place::local(Local(1)),
                        target: BlockId(2),
                        cancel: None,
                    },
                    terminator_span: Span::default(),
                },
                // bb2: ref_a = &mut a; lane = ScopeMergeBegin(ref_a)
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(2)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(2)),
                                value: Rvalue::Ref {
                                    region: Region::Static,
                                    mutability: Mutability::Exclusive,
                                    place: Place::local(Local(0)),
                                },
                            },
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(3)),
                            span: Span::default(),
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeMergeBegin {
                            addr: ScopeAddr::Native,
                        }),
                        args: vec![Operand::Move(Place::local(Local(2)))],
                        dest: Place::local(Local(3)),
                        target: BlockId(3),
                        cancel: None,
                    },
                    terminator_span: Span::default(),
                },
                // bb3: ref_b = &mut b; res = ScopeMergeCommit(ref_b, Move(lane), ())  <-- WRONG PARENT!
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(2)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(4)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(4)),
                                value: Rvalue::Ref {
                                    region: Region::Static,
                                    mutability: Mutability::Exclusive,
                                    place: Place::local(Local(1)),
                                },
                            },
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(5)),
                            span: Span::default(),
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeMergeCommit {
                            addr: ScopeAddr::Native,
                        }),
                        args: vec![
                            Operand::Move(Place::local(Local(4))),
                            Operand::Move(Place::local(Local(3))),
                            Operand::Const(ConstValue::Unit),
                        ],
                        dest: Place::local(Local(5)),
                        target: BlockId(4),
                        cancel: None,
                    },
                    terminator_span: Span::default(),
                },
                // bb4: cleanup & return
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(5)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(4)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(3)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::Drop {
                                place: Place::local(Local(1)),
                            },
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(1)),
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::Drop {
                                place: Place::local(Local(0)),
                            },
                            span: Span::default(),
                        },
                        Instruction {
                            kind: InstructionKind::StorageDead(Local(0)),
                            span: Span::default(),
                        },
                    ],
                    terminator: Terminator::Return {
                        value: Operand::Const(ConstValue::Unit),
                    },
                    terminator_span: Span::default(),
                },
            ],
        },
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![func],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let err = check_module(module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject ScopeMergeCommit targeting a mismatched parent scope");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("merge lane does not belong to target parent scope"),
        "expected merge parent mismatch rejection, got: {msg}"
    );
}

#[test]
fn forged_drop_with_read_only_scope_contract_violated_by_field_drop_is_rejected_by_checker() {
    // Lower a valid program where `Outer<@p>` has `fn drop(self~)` (unconstrained)
    // and field `Inner<@p>`'s `Drop` writes through `@p`. Then forge
    // `StateContractClause::ScopeReadOnly { region: 0 }` onto `Outer`'s `Drop`
    // signature and pass the original certificate directly to `zil-check`.
    // `zil-check` must independently reject the full-cleanup violation (§12 L530).
    let src = r#"
struct @S {
    val: i64,
}

struct Inner<@p> {
    node: S@p,
}

impl<@p> Drop for Inner<@p> {
    fn drop(self: Self~) {
        self.node.*.val = 99;
    }
}

struct Outer<@p> {
    inner: Inner<@p>,
}

impl<@p> Drop for Outer<@p> {
    fn drop(self: Self~) {
        let _y: i64 = self.inner.node.*.val;
    }
}

fn main() -> i32 {
    if true {
        let n: S@ = S { val: 7 }@;
        let _o: Outer<@n> = Outer { inner: Inner { node: n } };
    }
    return 0;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_drop_with.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 })
        .expect("unconstrained Drop solves");
    let mut patched = false;
    for f in &mut lowered.module.functions {
        if matches!(f.sig.role, FnRole::Drop(_)) && f.name.contains("Outer") {
            f.sig
                .state_contracts
                .push(StateContractClause::ScopeAccess(Box::new(
                    zil_ir::body::ScopeAccessContract::read_only(0),
                )));
            patched = true;
        }
    }
    assert!(patched, "expected Outer::drop function in lowered module");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged Drop with @p^ violated by field Inner::drop");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("scope access contract"),
        "expected scope contract violation error, got: {msg}"
    );
}

#[test]
fn forged_fn_with_read_only_scope_contract_writing_scope_ptr_is_rejected_by_checker() {
    // Lower a valid function writing through `Node@p` with no contract, then
    // forge `StateContractClause::ScopeAccess(ScopeAccessContract::read_only(0))`
    // onto its signature and hand the original certificate directly to `zil-check`.
    let src = r#"
struct @Node {
    x: i64,
}

fn mutate_node<@p>(n: Node@p) {
    n.*.x = 42;
}

fn main() -> i32 {
    let n: Node@ = Node { x: 1 }@;
    mutate_node(n);
    return i32(n.*.x);
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_fn_scope_ro.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 })
        .expect("unconstrained mutate_node solves");
    let mut patched = false;
    for f in &mut lowered.module.functions {
        if f.name.contains("mutate_node") {
            f.sig
                .state_contracts
                .push(StateContractClause::ScopeAccess(Box::new(
                    zil_ir::body::ScopeAccessContract::read_only(0),
                )));
            patched = true;
        }
    }
    assert!(patched, "expected mutate_node function in lowered module");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 }).expect_err(
        "zil-check must reject forged ScopeAccess read-only on a function that writes @p",
    );
    let msg = format!("{err:?}");
    assert!(
        msg.contains("scope access contract"),
        "expected scope contract violation error, got: {msg}"
    );
}

#[test]
fn forged_with_sync_contract_on_suspending_fn_is_rejected_by_checker() {
    let src = r#"
fn worker() -> i64 {
    yield_now();
    return 7;
}

fn main() -> i32 {
    return i32(worker());
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_with_sync.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 })
        .expect("unconstrained worker solves");
    let mut patched = false;
    for f in &mut lowered.module.functions {
        if f.name.contains("worker") {
            f.sig.state_contracts.push(StateContractClause::SyncOnly);
            patched = true;
        }
    }
    assert!(patched, "expected worker function in lowered module");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged `with sync` on suspending function");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("with sync"),
        "expected `with sync` violation error, got: {msg}"
    );
}

#[test]
fn forged_yield_now_inside_sync_block_is_rejected_by_checker() {
    let src = r#"
fn worker() -> i64 {
    yield_now();
    return 11;
}

fn main() -> i32 {
    return i32(worker());
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_sync_block.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let mut patched = false;
    for f in &mut lowered.module.functions {
        if f.name.contains("worker") {
            // Wrap the block containing YieldNow with SyncEnter before and SyncExit on its target.
            let mut yield_target = None;
            for blk in &mut f.body.blocks {
                if let Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::YieldNow),
                    target,
                    ..
                } = blk.terminator
                {
                    blk.instructions.insert(
                        0,
                        Instruction {
                            kind: InstructionKind::SyncEnter,
                            span: zil_base::Span::default(),
                        },
                    );
                    yield_target = Some(target);
                    patched = true;
                    break;
                }
            }
            if let Some(tgt) = yield_target {
                f.body.blocks[tgt.index()].instructions.insert(
                    0,
                    Instruction {
                        kind: InstructionKind::SyncExit,
                        span: zil_base::Span::default(),
                    },
                );
            }
        }
    }
    assert!(patched, "expected YieldNow block in worker");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged YieldNow inside SyncEnter/SyncExit");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("sync"),
        "expected sync block violation error, got: {msg}"
    );
}

#[test]
fn forged_unclosed_sync_enter_at_return_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    let x: i32 = sync { 42 };
    return x;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_unclosed_sync.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let mut stripped = false;
    for f in &mut lowered.module.functions {
        for blk in &mut f.body.blocks {
            let before = blk.instructions.len();
            blk.instructions
                .retain(|i| !matches!(i.kind, InstructionKind::SyncExit));
            if blk.instructions.len() < before {
                stripped = true;
            }
        }
    }
    assert!(stripped, "expected SyncExit in lowered module");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject unclosed SyncEnter at return");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("sync"),
        "expected unclosed sync violation error, got: {msg}"
    );
}

#[test]
fn forged_vec_push_with_shared_ref_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    xs.push(42);
    return i32(xs.len());
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_vec_push.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let mut downgraded = false;
    // Downgrade the `&mut Vec<i64>` borrow feeding `VecPush` to a shared `&Vec<i64>`.
    for f in &mut lowered.module.functions {
        for blk in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecPush),
                args,
                ..
            } = &blk.terminator
                && let Some(zil_ir::body::Operand::Move(p) | zil_ir::body::Operand::Copy(p)) =
                    args.first()
                && let zil_ir::body::PlaceRoot::Local(ref_local) = p.root
            {
                let old_ty = f.body.locals[ref_local.0 as usize].ty;
                if let Some(zil_ir::body::TyKind::Ref {
                    region, pointee, ..
                }) = lowered.module.tys.get(old_ty).cloned()
                {
                    let shared_ty = lowered.module.tys.intern(zil_ir::body::TyKind::Ref {
                        region,
                        mutability: zil_ir::body::Mutability::Shared,
                        pointee,
                    });
                    f.body.locals[ref_local.0 as usize].ty = shared_ty;
                    for inst in &mut blk.instructions {
                        if let InstructionKind::Assign {
                            dest,
                            value: zil_ir::body::Rvalue::Ref { mutability, .. },
                        } = &mut inst.kind
                            && dest.root == zil_ir::body::PlaceRoot::Local(ref_local)
                        {
                            *mutability = zil_ir::body::Mutability::Shared;
                            downgraded = true;
                        }
                    }
                }
            }
        }
    }
    assert!(downgraded, "expected mutable Vec borrow feeding VecPush");
    check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged VecPush taking &Vec<i64>");
}

#[test]
fn forged_async_task_scope_dropped_without_wait_is_rejected_by_checker() {
    // Strip `TaskScopeWait` from a valid `go` program so its `AsyncTaskScope` is dropped
    // without draining spawned children. `zil-check` must reject independently (`zil_async.md §5.1`).
    let src = r#"
fn main() -> i32 {
    let t = go { 1 };
    return t.wait();
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_no_scope_wait.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let mut stripped = false;
    for f in &mut lowered.module.functions {
        for blk in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::TaskScopeWait),
                target,
                ..
            } = blk.terminator
            {
                blk.terminator = Terminator::Goto { target };
                stripped = true;
            }
        }
    }
    assert!(stripped, "expected TaskScopeWait in lowered main");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject AsyncTaskScope dropped without TaskScopeWait");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("task scope") || msg.contains("AsyncTaskScope") || msg.contains("wait"),
        "expected unawaited task scope error, got: {msg}"
    );
}

#[test]
fn forged_go_spawn_capturing_sync_only_is_rejected_by_checker() {
    // Even if typeck checks are bypassed via hand-crafted/forged Body IR, `zil-check`
    // must reject any `GoSpawn` whose closure captures a `SyncOnly` type (`MutexGuard`).
    let src = r#"
fn main() -> i32 {
    mutex_create(1) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            mutex_unlock(g);
            let t = go { 1 };
            return t.wait();
        }
        .err(_) => return 0,
    };
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_go_synconly.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let guard_ty = lowered
        .module
        .functions
        .iter()
        .flat_map(|f| f.body.locals.iter().map(|l| l.ty))
        .find(|&ty| {
            matches!(
                lowered.module.tys.get(ty),
                Some(TyKind::Opaque(OpaqueTy::MutexGuard { .. }))
            )
        })
        .expect("MutexGuard local ty in module");

    // Forge a new `ClosureDef` carrying `guard_ty` in its captures and point `GoSpawn`'s closure local at it!
    let mut injected = false;
    let mut patch: Option<(usize, Local, zil_ir::body::ClosureId, zil_ir::body::ArgsId)> = None;
    for (fi, f) in lowered.module.functions.iter().enumerate() {
        for blk in &f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::GoSpawn),
                args,
                ..
            } = &blk.terminator
                && let Some(Operand::Move(p) | Operand::Copy(p)) = args.get(1)
                && let PlaceRoot::Local(cl_loc) = p.root
                && let Some(TyKind::Closure { def, args: cargs }) = lowered
                    .module
                    .tys
                    .get(f.body.locals[cl_loc.index()].ty)
                    .cloned()
            {
                patch = Some((fi, cl_loc, def, cargs));
                break;
            }
        }
    }
    if let Some((fi, cl_loc, def, cargs)) = patch {
        let mut new_def = lowered.module.tys.closure(def).expect("cdef").clone();
        new_def.captures.push(guard_ty);
        let new_cid = lowered.module.tys.add_closure(new_def);
        let new_ty = lowered.module.tys.intern(TyKind::Closure {
            def: new_cid,
            args: cargs,
        });
        lowered.module.functions[fi].body.locals[cl_loc.index()].ty = new_ty;
        injected = true;
    }
    assert!(
        injected,
        "expected GoSpawn closure to inject SyncOnly capture"
    );
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged GoSpawn closure capturing SyncOnly");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("SyncOnly") || msg.contains("sync"),
        "expected SyncOnly rejection, got: {msg}"
    );
}

#[test]
fn forged_reservation_across_suspend_is_rejected_by_checker() {
    // Hand-forged Body IR: hold an initialized `AsyncTaskReservation` local live across
    // a `YieldNow` suspension point. `zil-check` must reject it independently because
    // `AsyncTaskReservation` is `SyncOnly` (`spec/async.md §4.5, §12`).
    let src = r#"
fn work(x: i32) -> i32 {
    return x + 1;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41);
        return t.wait();
    }
    return 0;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_res_yield.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");

    // Insert a `YieldNow` block right before the `TaskReserveStart` call while the reservation
    // local is initialized and live!
    let mut injected = false;
    for f in &mut lowered.module.functions {
        let mut target_blk = None;
        for (bi, blk) in f.body.blocks.iter().enumerate() {
            if matches!(
                blk.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::TaskReserveStart),
                    ..
                }
            ) {
                target_blk = Some(bi);
                break;
            }
        }
        if let Some(bi) = target_blk {
            let unit_ty = lowered.module.tys.intern(TyKind::Unit);
            let yield_dest = Local(f.body.locals.len() as u32);
            f.body.locals.push(LocalDecl {
                ty: unit_ty,
                name: Some("forged_yield".into()),
            });
            let orig_term =
                std::mem::replace(&mut f.body.blocks[bi].terminator, Terminator::Unreachable);
            let next_id = BlockId::from_index(f.body.blocks.len());
            f.body.blocks[bi].terminator = Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::YieldNow),
                args: Vec::new(),
                dest: Place::local(yield_dest),
                target: next_id,
                cancel: None,
            };
            f.body.blocks.push(Block {
                instructions: Vec::new(),
                terminator: orig_term,
                terminator_span: Span::new(zil_base::FileId(0), 0, 0),
            });
            injected = true;
            break;
        }
    }
    assert!(
        injected,
        "expected TaskReserveStart block in lowered main to inject YieldNow"
    );
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject AsyncTaskReservation live across forged YieldNow");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("SyncOnly") || msg.contains("suspend") || msg.contains("EdgeNotCovered"),
        "expected SyncOnly/suspend rejection, got: {msg}"
    );
}

#[test]
fn forged_reservation_wrong_scope_at_start_is_rejected_by_checker() {
    // Forged Body IR: redirect `TaskReserveStart`'s `args[0]` (target scope handle) to a
    // DIFFERENT `AsyncTaskScope` local than the one recorded when `TaskTryReserve` ran.
    // `zil-check` must reject the scope identity mismatch (`spec/async.md §4.5`).
    let src = r#"
fn work(x: i32) -> i32 {
    return x + 1;
}

fn main() -> i32 {
    let grp = TaskGroup.new(2);
    let r = go { 1 };
    let a = r.wait();
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(a);
        return t.wait();
    }
    return 0;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_res_scope.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");

    // In main, create a fresh `AsyncTaskScope` local via `TaskScopeNew` and swap `args[0]`
    // of `TaskReserveStart` to point to this unrelated scope!
    let mut patched = false;
    for f in &mut lowered.module.functions {
        let scope_ty = f
            .body
            .locals
            .iter()
            .find(|l| {
                matches!(
                    lowered.module.tys.get(l.ty),
                    Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }))
                )
            })
            .map(|l| l.ty);
        let Some(scope_ty) = scope_ty else {
            continue;
        };
        let mut start_bi = None;
        for (bi, blk) in f.body.blocks.iter().enumerate() {
            if matches!(
                blk.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::TaskReserveStart),
                    ..
                }
            ) {
                start_bi = Some(bi);
                break;
            }
        }
        if let Some(bi) = start_bi {
            let fake_scope = Local(f.body.locals.len() as u32);
            f.body.locals.push(LocalDecl {
                ty: scope_ty,
                name: Some("forged_scope".into()),
            });
            let mut orig_term =
                std::mem::replace(&mut f.body.blocks[bi].terminator, Terminator::Unreachable);
            if let Terminator::Call { ref mut args, .. } = orig_term {
                args[0] = Operand::Copy(Place::local(fake_scope));
            }
            let next_id = BlockId::from_index(f.body.blocks.len());
            f.body.blocks[bi].terminator = Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::TaskScopeNew),
                args: Vec::new(),
                dest: Place::local(fake_scope),
                target: next_id,
                cancel: None,
            };
            f.body.blocks.push(Block {
                instructions: Vec::new(),
                terminator: orig_term,
                terminator_span: Span::new(zil_base::FileId(0), 0, 0),
            });
            patched = true;
            break;
        }
    }
    assert!(patched, "expected TaskReserveStart in main");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject TaskReserveStart targeting mismatched scope");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("scope") || msg.contains("Scope") || msg.contains("EdgeNotCovered"),
        "expected scope mismatch rejection, got: {msg}"
    );
}

#[test]
fn independent_check_async_deployment_rejects_policy_violations() {
    use zil_base::AsyncDeploymentPolicy;
    use zil_check::check_async_deployment;

    // 1. Bare-metal without blocking pool rejects `blocking(...)`.
    let blocking_src = r#"
fn main() -> i32 {
    return blocking(() -> i32 => 5);
}
"#;
    let lowered = zil_typeck::lower_source("dep_block.zil", blocking_src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let verified =
        check_module(lowered.module, &cert, CheckBudget { steps: 300_000 }).expect("checks");
    let bm = AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: false,
        ..AsyncDeploymentPolicy::default()
    };
    let err = check_async_deployment(verified.module(), &bm)
        .expect_err("independent checker must reject blocking on bare-metal without pool");
    assert_eq!(err.code, "E-ASYNC-BARE-METAL-BLOCKING");

    // 2. Fallible capacity with cap=1 rejects 2 concurrent `go` spawns.
    let two_go_src = r#"
fn work(x: i32) -> i32 {
    yield_now();
    return x;
}
fn main() -> i32 {
    let a = go { work(1) };
    let b = go { work(2) };
    return a.wait() + b.wait();
}
"#;
    let lowered = zil_typeck::lower_source("dep_cap.zil", two_go_src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let verified =
        check_module(lowered.module, &cert, CheckBudget { steps: 300_000 }).expect("checks");
    let cap1 = AsyncDeploymentPolicy {
        fallible_capacity: true,
        default_group_capacity: Some(1),
        ..AsyncDeploymentPolicy::default()
    };
    let err = check_async_deployment(verified.module(), &cap1)
        .expect_err("independent checker must reject 2 concurrent go under cap=1");
    assert_eq!(err.code, "E-ASYNC-CAPACITY-EXCEEDED");
}

#[test]
fn forged_rvalue_reserve_deref_is_rejected_by_checker() {
    // Take a valid program holding a shared reference `r = x^` and dereferencing `r.*`,
    // then rewrite the IR instruction `Rvalue::Ref` into `Rvalue::Reserve`. `zil-check`
    // must reject both Raw and Wire modules because `Rvalue::Reserve` anchors may never
    // be dereferenced or escaped.
    let src = r#"
fn main() -> i32 {
    var x = 42;
    let r = x^;
    r.*
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_reserve_deref.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 }).expect("solves");
    let mut rewrote = false;
    for f in &mut lowered.module.functions {
        for blk in &mut f.body.blocks {
            for inst in &mut blk.instructions {
                if let InstructionKind::Assign {
                    value:
                        rv @ Rvalue::Ref {
                            mutability: Mutability::Shared,
                            ..
                        },
                    ..
                } = &mut inst.kind
                {
                    let (region, place) = match rv {
                        Rvalue::Ref { region, place, .. } => (*region, place.clone()),
                        _ => unreachable!(),
                    };
                    *rv = Rvalue::Reserve { region, place };
                    rewrote = true;
                }
            }
        }
    }
    assert!(rewrote, "expected shared Rvalue::Ref in lowered main");
    let wire_bytes = zil_ir::body::encode_module(&lowered.module);
    let wire_mod = zil_ir::body::decode_module(&wire_bytes).expect("wire roundtrip");
    let err_raw = check_module(lowered.module, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject dereferenced Rvalue::Reserve in raw IR");
    let err_wire = check_module(wire_mod, &cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject dereferenced Rvalue::Reserve in wire IR");
    assert!(
        format!("{err_raw:?}").contains("Rvalue::Reserve"),
        "unexpected raw error: {err_raw:?}"
    );
    assert!(
        format!("{err_wire:?}").contains("Rvalue::Reserve"),
        "unexpected wire error: {err_wire:?}"
    );
}

#[test]
fn forged_composite_pool_key_field_ptr_scope_rejected_raw_and_wire() {
    // Start from a valid, independently verified positive control program so every
    // `init`/`variants`/`loans`/`scope_owners` fact in the baseline certificate is
    // genuine. Then surgically mutate `p.ka` -> `p.kb` in the IR and forge
    // `field_ptr_scopes` on the join block to claim `p.kb` belongs to `pa`.
    // Independent `zil-check` must reject specifically on invariant/scope soundness
    // (never early `UseOfMaybeUninit` / `MissingInvariant`), on both raw and Wire v10.
    let src = r#"
struct Pair<@p> {
    ka: Key<@p>,
    kb: Key<@p>,
}

fn good(cond: bool) -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let p = if cond {
        Pair { ka: pa.put(1), kb: pb.put(2) }
    } else {
        Pair { ka: pa.put(3), kb: pb.put(4) }
    };
    let _keep_ka = p.ka;
    let _keep_kb = p.kb;
    let k = p.ka;
    pa.get(k) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
"#;
    let lowered = zil_typeck::lower_source("forged_pool_field.zil", src).expect("lowers");
    let baseline_cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 })
        .expect("positive control must solve");
    check_module(
        lowered.module.clone(),
        &baseline_cert,
        CheckBudget { steps: 300_000 },
    )
    .expect("positive control must pass independent zil-check");

    // 1. Mutate ONLY the LAST field projection reading `p.ka` (field 0) -> `p.kb` (field 1)
    // (keeping `_keep_ka` and `_keep_kb` so both `p.0` and `p.1` stay in the PlaceTable).
    // Both fields have identical IR type `Key<@p>`, so the mutated IR remains completely
    // well-typed and well-initialized; only the `Pool` instance provenance mismatches!
    let mut mutated_mod = lowered.module.clone();
    let f = &mut mutated_mod.functions[0];
    let (pair_local, pair_adt) = f
        .body
        .locals
        .iter()
        .enumerate()
        .find_map(|(i, d)| match mutated_mod.tys.get(d.ty) {
            Some(TyKind::Adt { adt, .. }) if mutated_mod.tys.adt(*adt).name.contains("Pair") => {
                Some((Local(i as u32), *adt))
            }
            _ => None,
        })
        .expect("expected Pair local");

    let mut last_ka_read: Option<(usize, usize)> = None;
    for (bi, blk) in f.body.blocks.iter().enumerate() {
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if let InstructionKind::Assign {
                value: Rvalue::Use(Operand::Copy(place) | Operand::Move(place)),
                ..
            } = &inst.kind
                && place.root == zil_ir::body::PlaceRoot::Local(pair_local)
                && let [Projection::Field(fr)] = place.projections.as_slice()
                && fr.adt == pair_adt
                && fr.field == zil_ir::body::FieldIdx(0)
            {
                last_ka_read = Some((bi, ii));
            }
        }
    }
    let (target_bi, target_ii) = last_ka_read.expect("expected `p.ka` read in lowered IR");
    if let InstructionKind::Assign {
        value: Rvalue::Use(Operand::Copy(place) | Operand::Move(place)),
        ..
    } = &mut f.body.blocks[target_bi].instructions[target_ii].kind
        && let [Projection::Field(fr)] = place.projections.as_mut_slice()
    {
        fr.field = zil_ir::body::FieldIdx(1);
    }

    // Without forging the cert, independent `zil-check` rejects directly on Pool key mismatch.
    let err_unforged = check_module(
        mutated_mod.clone(),
        &baseline_cert,
        CheckBudget { steps: 300_000 },
    )
    .expect_err("mutated p.kb read with honest cert must be rejected");
    let err_unforged_str = format!("{err_unforged:?}");
    assert!(
        err_unforged_str.contains("Pool key does not belong to this Pool instance"),
        "expected wrong-pool rejection for mutated p.kb, got: {err_unforged_str}"
    );
    assert!(
        !err_unforged_str.contains("UseOfMaybeUninit")
            && !err_unforged_str.contains("MissingInvariant"),
        "must not fail early on uninit/missing invariant: {err_unforged_str}"
    );

    // 2. Now forge `field_ptr_scopes` on the join block in the otherwise-valid certificate
    // so `p.1` (`kb`) falsely claims `pa`'s `ScopeIdentity`.
    let mut forged_cert = baseline_cert.clone();
    let mut forged_count = 0usize;
    for inv in &mut forged_cert.functions[0].invariants {
        let pa_scope = inv.field_ptr_scopes.iter().find_map(|c| {
            if c.place.root == zil_ir::body::PlaceRoot::Local(pair_local)
                && matches!(
                    c.place.projections.as_slice(),
                    [Projection::Field(fr)]
                        if fr.adt == pair_adt && fr.field == zil_ir::body::FieldIdx(0)
                )
            {
                Some(c.identity)
            } else {
                None
            }
        });
        if let Some(pa_id) = pa_scope {
            for claim in &mut inv.field_ptr_scopes {
                if claim.place.root == zil_ir::body::PlaceRoot::Local(pair_local)
                    && matches!(
                        claim.place.projections.as_slice(),
                        [Projection::Field(fr)]
                            if fr.adt == pair_adt && fr.field == zil_ir::body::FieldIdx(1)
                    )
                {
                    assert_ne!(
                        claim.identity, pa_id,
                        "honest join invariant must distinguish pa vs pb scopes"
                    );
                    claim.identity = pa_id;
                    forged_count += 1;
                }
            }
        }
    }
    assert!(
        forged_count > 0,
        "expected honest join invariant carrying distinct field_ptr_scopes for Pair.ka and Pair.kb"
    );

    let wire_mod_bytes = zil_ir::body::encode_module(&mutated_mod);
    let wire_cert_bytes = zil_ir::body::encode_certificate(&forged_cert);
    let wire_mod = zil_ir::body::decode_module(&wire_mod_bytes).expect("wire mod roundtrip");
    let wire_cert =
        zil_ir::body::decode_certificate(&wire_cert_bytes).expect("wire cert roundtrip");
    assert_eq!(
        wire_cert, forged_cert,
        "wire v10 cert roundtrip must be lossless"
    );

    let err_raw = check_module(mutated_mod, &forged_cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged field_ptr_scopes on raw IR");
    let err_wire = check_module(wire_mod, &wire_cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged field_ptr_scopes on Wire v10 IR");
    for (tag, err) in [("raw", err_raw), ("wire", err_wire)] {
        let msg = format!("{err:?}");
        assert!(
            msg.contains("EdgeNotCovered"),
            "expected EdgeNotCovered for forged field_ptr_scopes ({tag}), got: {msg}"
        );
        assert!(
            !msg.contains("UseOfMaybeUninit") && !msg.contains("MissingInvariant"),
            "forged field_ptr_scopes ({tag}) must not fail early on uninit/missing invariant: {msg}"
        );
    }
}

#[test]
fn forged_empty_container_claim_rejected_raw_and_wire() {
    // Start from a valid positive control where `keys` is populated on both branches
    // (so `keys` is NOT empty at the join block). Verify the honest certificate passes
    // `zil-check`, then test TWO distinct forged claims at the join block:
    //   (a) adding `keys` to `empty_containers` while keeping its `ptr_scopes` claim
    //       (must reject with `CertificateShape`), and
    //   (b) replacing `keys`'s `ptr_scopes` claim with `empty_containers`
    //       (well-formed certificate shape, must reject on `EdgeNotCovered`!).
    // Neither case may fail early on `UseOfMaybeUninit` or `MissingInvariant`.
    let src = r#"
fn ok_vec(cond: bool) -> i32 {
    var pa = Pool.<i64>.new();
    var keys = Vec.<Key<@pa>>.new();
    if cond {
        keys.push(pa.put(1));
    } else {
        keys.push(pa.put(2));
    }
    return i32(keys.len());
}
"#;
    let lowered = zil_typeck::lower_source("forged_empty_vec.zil", src).expect("lowers");
    let baseline_cert = solve_module(&lowered.module, SolveBudget { steps: 300_000 })
        .expect("positive control must solve");
    check_module(
        lowered.module.clone(),
        &baseline_cert,
        CheckBudget { steps: 300_000 },
    )
    .expect("positive control must pass independent zil-check");

    let f = &lowered.module.functions[0];
    let vec_local = f
        .body
        .locals
        .iter()
        .enumerate()
        .find_map(|(i, d)| match lowered.module.tys.get(d.ty) {
            Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. })) => Some(Local(i as u32)),
            _ => None,
        })
        .expect("expected Vec local");

    // (a) Contradictory shape: local claimed in BOTH `ptr_scopes` and `empty_containers`.
    let mut contradictory_cert = baseline_cert.clone();
    let mut forged_count = 0usize;
    for inv in &mut contradictory_cert.functions[0].invariants {
        if inv.ptr_scopes.iter().any(|c| c.holder == vec_local)
            && !inv.empty_containers.contains(&vec_local)
        {
            inv.empty_containers.push(vec_local);
            inv.empty_containers.sort_unstable();
            forged_count += 1;
        }
    }
    assert!(
        forged_count > 0,
        "expected honest join invariant where Vec<Key<@pa>> is non-empty with tracked ptr_scopes"
    );
    let err_shape = check_module(
        lowered.module.clone(),
        &contradictory_cert,
        CheckBudget { steps: 300_000 },
    )
    .expect_err("contradictory ptr_scopes + empty_containers must be rejected");
    assert!(
        format!("{err_shape:?}").contains("empty_container"),
        "expected empty_container CertificateShape error, got: {err_shape:?}"
    );

    // (b) Well-formed certificate shape replacing `ptr_scopes` with `empty_containers` on
    // a join block whose incoming edges actually pushed elements into `keys`.
    let mut forged_cert = baseline_cert.clone();
    for inv in &mut forged_cert.functions[0].invariants {
        if inv.ptr_scopes.iter().any(|c| c.holder == vec_local) {
            inv.ptr_scopes.retain(|c| c.holder != vec_local);
            inv.empty_containers.push(vec_local);
            inv.empty_containers.sort_unstable();
        }
    }

    let wire_mod_bytes = zil_ir::body::encode_module(&lowered.module);
    let wire_cert_bytes = zil_ir::body::encode_certificate(&forged_cert);
    let wire_mod = zil_ir::body::decode_module(&wire_mod_bytes).expect("wire mod roundtrip");
    let wire_cert =
        zil_ir::body::decode_certificate(&wire_cert_bytes).expect("wire cert roundtrip");
    assert_eq!(
        wire_cert, forged_cert,
        "wire v10 empty_containers roundtrip must be lossless"
    );

    let err_raw = check_module(lowered.module, &forged_cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged empty_containers on raw IR");
    let err_wire = check_module(wire_mod, &wire_cert, CheckBudget { steps: 300_000 })
        .expect_err("zil-check must reject forged empty_containers on Wire v10 IR");
    for (tag, err) in [("raw", err_raw), ("wire", err_wire)] {
        let msg = format!("{err:?}");
        assert!(
            msg.contains("EdgeNotCovered"),
            "expected EdgeNotCovered for forged empty_containers ({tag}), got: {msg}"
        );
        assert!(
            !msg.contains("UseOfMaybeUninit") && !msg.contains("MissingInvariant"),
            "forged empty_containers ({tag}) must not fail early on uninit/missing invariant: {msg}"
        );
    }
}
