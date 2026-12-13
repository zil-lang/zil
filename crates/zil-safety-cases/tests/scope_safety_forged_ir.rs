//! Independent checker (`zil-check`) forged Body IR and forged certificate
//! rejection tests for scope safety laws and receiver field contracts:
//! 1. Forged `BlockInvariant.neq` claiming `i != j` without a proving guard
//! 2. Forged `with self{stats~}` (`ReceiverFieldsBounded`) whose Body IR writes `self.items`
//! 3. Forged `InstructionKind::Swap` with ancestor/descendant overlap (`swap(w, w.inner)`)
//! 4. Forged `InstructionKind::Swap` smuggling a local borrow through an external `&mut &i32`

use zil_base::Span;
use zil_check::{CheckBudget, check_module};
use zil_ir::body::{
    Block, BlockId, BlockInvariant, Body, Certificate, FieldIdx, FnId, FnRole, FnSig, Function,
    FunctionCertificate, Instruction, InstructionKind, IntTy, Local, LocalDecl, Module, Mutability,
    NeqClaim, Operand, ParamEnv, Place, PlaceRoot, Projection, Region, ResumeMode, Rvalue,
    StateContractClause, Terminator, TyKind, TyTable,
};
use zil_solve::{Budget as SolveBudget, solve_module};

#[test]
fn forged_neq_claim_in_certificate_is_rejected_by_checker() {
    // Program has a join block (via an unrelated `if flag`) followed by two
    // mutable borrows `arr[i]~` and `arr[j]~` WITHOUT any `i != j` guard.
    let src = r#"
fn unguarded(arr: [i32; 4]~, i: usize, j: usize, flag: bool) -> i32 {
    var k: i32 = 0
    if flag {
        k = 1
    } else {
        k = 2
    }
    let a: i32~ = arr[i]~
    let b: i32~ = arr[j]~
    a.* = k
    b.* = k + 1
    return a.* + b.*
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
    var k: i32 = 0
    if flag {
        k = 1
    } else {
        k = 2
    }
    if i != j {
        let a: i32~ = arr[i]~
        let b: i32~ = arr[j]~
        a.* = k
        b.* = k + 1
        return a.* + b.*
    }
    return 0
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
            });
        }
    }
    assert!(!forged_invs.is_empty(), "expected at least one join block");
    let forged_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: forged_invs,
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
        self.items = self.items + 1
    }
}
fn main() -> i32 {
    var c = Counter { items: 1, stats: 2 }
    c.bump()
    return c.items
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
