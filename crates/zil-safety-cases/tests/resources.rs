//! Owned struct `impl Drop` bindings, foreign calls and `Vec<T>` intrinsics
//! with ordinary call effects. Verdicts come from the full solve → check pipeline.

use zil_ir::body::*;
use zil_safety_cases::*;

fn reason(v: &Verdict) -> String {
    let text = format!("{v:?}");
    for k in [
        "LeakedObligation",
        "UseOfUninit",
        "DropBinding",
        "cleanup entry is neither called nor named",
        "foreign signature outside the C value ABI",
        "TypeMismatch",
        "Unspecified",
        "Accepted",
    ] {
        if text.contains(k) {
            return k.to_string();
        }
    }
    text
}

fn call(callee: Callee, args: Vec<Operand>, dest: Place, target: BlockId) -> Terminator {
    Terminator::Call {
        callee,
        args,
        dest,
        target,
        cancel: None,
    }
}

struct Owned {
    m: ModuleBuilder,
    adt: AdtId,
    ty: TyId,
    self_mut: TyId,
}

/// `struct Mark { code: i32 }`, optionally with a user `impl Drop`.
fn mark(user_drop: bool) -> Owned {
    let mut m = ModuleBuilder::new();
    let i32 = m.t.i32;
    let (adt, ty) = m.adt("m.Mark", AdtKind::Record, user_drop, &[("Mark", &[i32])]);
    let self_mut = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: ty,
    });
    Owned {
        m,
        adt,
        ty,
        self_mut,
    }
}

/// `impl Drop for Mark { fn drop(self~) {} }`
fn drop_entry(r: &mut Owned, params: &[TyId]) -> FnId {
    let unit = r.m.t.unit;
    let mut f = FnBuilder::new("Mark.drop", params, unit).drop_entry(r.adt);
    let b = f.block();
    f.terminate(b, ret_unit());
    r.m.function(f)
}

/// `fn f() { let m = Mark{code: 7}; <drop m if close> }`
fn create(r: &mut Owned, close: bool) {
    let unit = r.m.t.unit;
    let empty = r.m.t.empty;
    let mut f = FnBuilder::new("f", &[], unit);
    let b0 = f.block();
    let m = f.local(r.ty);
    f.assign(
        b0,
        l(m),
        Rvalue::Aggregate {
            kind: AggregateKind::Adt {
                adt: r.adt,
                variant: VariantIdx(0),
                args: empty,
            },
            operands: vec![int(7)],
        },
    );
    if close {
        f.push(b0, InstructionKind::Drop { place: l(m) });
    }
    f.terminate(b0, ret_unit());
    r.m.function(f);
}

#[test]
fn a_created_owned_struct_dropped_at_scope_end_is_accepted() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    drop_entry(&mut r, &[self_mut]);
    create(&mut r, true);
    assert_eq!(reason(&verdict(r.m.finish())), "Accepted");
}

#[test]
fn a_created_owned_struct_never_dropped_is_leaked() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    drop_entry(&mut r, &[self_mut]);
    create(&mut r, false);
    assert_eq!(reason(&verdict(r.m.finish())), "LeakedObligation");
}

#[test]
fn aggregate_arguments_follow_the_struct_fields() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    drop_entry(&mut r, &[self_mut]);
    let unit = r.m.t.unit;
    let empty = r.m.t.empty;
    let mut f = FnBuilder::new("f", &[], unit);
    let b0 = f.block();
    let m = f.local(r.ty);
    f.assign(
        b0,
        l(m),
        Rvalue::Aggregate {
            kind: AggregateKind::Adt {
                adt: r.adt,
                variant: VariantIdx(0),
                args: empty,
            },
            operands: vec![Operand::Const(ConstValue::Bool(true))],
        },
    );
    f.push(b0, InstructionKind::Drop { place: l(m) });
    f.terminate(b0, ret_unit());
    r.m.function(f);
    assert_eq!(reason(&verdict(r.m.finish())), "TypeMismatch");
}

#[test]
fn a_user_drop_struct_needs_its_cleanup_entry() {
    let mut r = mark(true);
    create(&mut r, true);
    assert_eq!(reason(&verdict(r.m.finish())), "DropBinding");
}

#[test]
fn a_cleanup_entry_takes_exactly_self_mut() {
    let mut r = mark(true);
    let i32 = r.m.t.i32;
    drop_entry(&mut r, &[i32]);
    assert_eq!(reason(&verdict(r.m.finish())), "DropBinding");
}

#[test]
fn a_cleanup_entry_of_a_struct_without_user_drop_is_rejected() {
    let mut r = mark(false);
    let self_mut = r.self_mut;
    drop_entry(&mut r, &[self_mut]);
    assert_eq!(reason(&verdict(r.m.finish())), "DropBinding");
}

#[test]
fn two_cleanup_entries_for_one_struct_are_rejected() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    drop_entry(&mut r, &[self_mut]);
    drop_entry(&mut r, &[self_mut]);
    assert_eq!(reason(&verdict(r.m.finish())), "DropBinding");
}

#[test]
fn calling_a_cleanup_entry_directly_is_rejected() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    let entry = drop_entry(&mut r, &[self_mut]);
    let unit = r.m.t.unit;
    let mut f = FnBuilder::new("f", &[self_mut], unit);
    let (b0, b1) = (f.block(), f.block());
    let u = f.local(unit);
    f.terminate(
        b0,
        call(Callee::Direct(entry), vec![mv(l(f.param(0)))], l(u), b1),
    );
    f.terminate(b1, ret_unit());
    r.m.function(f);
    assert_eq!(
        reason(&verdict(r.m.finish())),
        "cleanup entry is neither called nor named"
    );
}

#[test]
fn naming_a_cleanup_entry_as_a_value_is_rejected() {
    let mut r = mark(true);
    let self_mut = r.self_mut;
    let entry = drop_entry(&mut r, &[self_mut]);
    let unit = r.m.t.unit;
    let ptr = r.m.ty(TyKind::FnPtr {
        params: vec![self_mut],
        result: unit,
    });
    let mut f = FnBuilder::new("f", &[], unit);
    let b0 = f.block();
    let p = f.local(ptr);
    f.assign(b0, l(p), Rvalue::FnRef(entry));
    f.terminate(b0, ret_unit());
    r.m.function(f);
    assert_eq!(
        reason(&verdict(r.m.finish())),
        "cleanup entry is neither called nor named"
    );
}

#[test]
fn a_foreign_call_with_c_scalars_is_accepted() {
    let mut m = ModuleBuilder::new();
    let i32 = m.t.i32;
    m.foreigns.push(ForeignDecl {
        symbol: "putchar".into(),
        abi: ForeignAbi::C,
        params: vec![i32],
        result: i32,
        noescape_params: Vec::new(),
        callback_role: None,
        thread_async_driver_transfer: false,
    });
    let mut f = FnBuilder::new("f", &[], i32);
    let (b0, b1) = (f.block(), f.block());
    let r = f.local(i32);
    f.terminate(
        b0,
        call(Callee::Foreign(ForeignId(0)), vec![int(65)], l(r), b1),
    );
    f.terminate(b1, Terminator::Return { value: copy(l(r)) });
    m.function(f);
    assert_eq!(reason(&verdict(m.finish())), "Accepted");
}

#[test]
fn a_foreign_signature_with_an_address_is_rejected() {
    let mut m = ModuleBuilder::new();
    let i32 = m.t.i32;
    let unit = m.t.unit;
    let r_ty = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: i32,
    });
    m.foreigns.push(ForeignDecl {
        symbol: "poke".into(),
        abi: ForeignAbi::C,
        params: vec![r_ty],
        result: unit,
        noescape_params: Vec::new(),
        callback_role: None,
        thread_async_driver_transfer: false,
    });
    let mut f = FnBuilder::new("f", &[], unit);
    let (b0, b1) = (f.block(), f.block());
    let x = f.local(i32);
    let r = f.local(r_ty);
    let u = f.local(unit);
    f.assign(b0, l(x), Rvalue::Use(int(1)));
    f.assign(
        b0,
        l(r),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            place: l(x),
        },
    );
    f.terminate(
        b0,
        call(Callee::Foreign(ForeignId(0)), vec![mv(l(r))], l(u), b1),
    );
    f.terminate(b1, ret_unit());
    m.function(f);
    assert_eq!(
        reason(&verdict(m.finish())),
        "foreign signature outside the C value ABI"
    );
}

struct VecCase {
    m: ModuleBuilder,
    item_ty: TyId,
    vec_ty: TyId,
    vec_mut: TyId,
    vec_ref: TyId,
    push_result: TyId,
}

/// `struct Item { mark: Mark }` and `Vec<Item>`.
fn vec_case() -> VecCase {
    let mut m = ModuleBuilder::new();
    let (_, _, owned) = m.resource("m.Mark");
    let (_, item_ty) = m.adt("m.Item", AdtKind::Record, false, &[("Item", &[owned])]);
    let vec_ty = m.ty(TyKind::Opaque(OpaqueTy::Vec { element: item_ty }));
    let vec_mut = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Exclusive,
        pointee: vec_ty,
    });
    let vec_ref = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: vec_ty,
    });
    let unit = m.t.unit;
    let push_result = m.ty(TyKind::ErrorUnion {
        ok: unit,
        err: item_ty,
    });
    m.ty(TyKind::Int(IntTy::I64));
    VecCase {
        m,
        item_ty,
        vec_ty,
        vec_mut,
        vec_ref,
        push_result,
    }
}

fn push_item(reuse: bool) -> Module {
    let mut c = vec_case();
    let unit = c.m.t.unit;
    let mut f = FnBuilder::new("f", &[c.item_ty], unit);
    let (b0, b1, b2, b3) = (f.block(), f.block(), f.block(), f.block());
    let s = f.local(c.vec_ty);
    let d1 = f.local(c.vec_mut);
    let d2 = f.local(c.vec_mut);
    let r = f.local(c.push_result);
    let r2 = f.local(c.push_result);
    f.terminate(
        b0,
        call(Callee::Intrinsic(IntrinsicOp::VecNew), vec![], l(s), b1),
    );
    f.assign(
        b1,
        l(d1),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            place: l(s),
        },
    );
    f.terminate(
        b1,
        call(
            Callee::Intrinsic(IntrinsicOp::VecTryPush),
            vec![mv(l(d1)), mv(l(f.param(0)))],
            l(r),
            b2,
        ),
    );
    if reuse {
        f.assign(
            b2,
            l(d2),
            Rvalue::Ref {
                region: Region::Static,
                mutability: Mutability::Exclusive,
                place: l(s),
            },
        );
        f.terminate(
            b2,
            call(
                Callee::Intrinsic(IntrinsicOp::VecTryPush),
                vec![mv(l(d2)), mv(l(f.param(0)))],
                l(r2),
                b3,
            ),
        );
    } else {
        f.terminate(b2, goto(b3));
    }
    f.push(b3, InstructionKind::Drop { place: l(r) });
    if reuse {
        f.push(b3, InstructionKind::Drop { place: l(r2) });
    }
    f.push(b3, InstructionKind::Drop { place: l(s) });
    f.terminate(b3, ret_unit());
    c.m.function(f);
    c.m.finish()
}

#[test]
fn pushing_an_owned_struct_into_a_vec_and_dropping_both_is_accepted() {
    assert_eq!(reason(&verdict(push_item(false))), "Accepted");
}

#[test]
fn a_pushed_struct_is_moved() {
    assert_eq!(reason(&verdict(push_item(true))), "UseOfUninit");
}

#[test]
fn the_rejected_value_of_a_vec_try_push_must_be_settled() {
    let mut c = vec_case();
    let unit = c.m.t.unit;
    let mut f = FnBuilder::new("f", &[c.item_ty], unit);
    let (b0, b1, b2) = (f.block(), f.block(), f.block());
    let s = f.local(c.vec_ty);
    let d = f.local(c.vec_mut);
    let r = f.local(c.push_result);
    f.terminate(
        b0,
        call(Callee::Intrinsic(IntrinsicOp::VecNew), vec![], l(s), b1),
    );
    f.assign(
        b1,
        l(d),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            place: l(s),
        },
    );
    f.terminate(
        b1,
        call(
            Callee::Intrinsic(IntrinsicOp::VecTryPush),
            vec![mv(l(d)), mv(l(f.param(0)))],
            l(r),
            b2,
        ),
    );
    f.push(b2, InstructionKind::Drop { place: l(s) });
    f.terminate(b2, ret_unit());
    c.m.function(f);
    assert_eq!(reason(&verdict(c.m.finish())), "LeakedObligation");
}

#[test]
fn vec_element_borrow_is_accepted_when_ended_before_drop() {
    let mut c = vec_case();
    let unit = c.m.t.unit;
    let elem_ref = c.m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: c.item_ty,
    });
    let mut f = FnBuilder::new("f", &[], unit);
    let (b0, b1, b2) = (f.block(), f.block(), f.block());
    let s = f.local(c.vec_ty);
    let d = f.local(c.vec_ref);
    let r = f.local(elem_ref);
    f.terminate(
        b0,
        call(Callee::Intrinsic(IntrinsicOp::VecNew), vec![], l(s), b1),
    );
    f.assign(
        b1,
        l(d),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s),
        },
    );
    f.terminate(
        b1,
        call(
            Callee::Intrinsic(IntrinsicOp::VecBorrow {
                mutability: Mutability::Shared,
            }),
            vec![
                copy(l(d)),
                Operand::Const(ConstValue::Int {
                    ty: IntTy::I64,
                    bits: 0,
                }),
            ],
            l(r),
            b2,
        ),
    );
    // `r` is dead here, so dropping `s` is safe.
    f.push(b2, InstructionKind::Drop { place: l(s) });
    f.terminate(b2, ret_unit());
    c.m.function(f);
    assert_eq!(reason(&verdict(c.m.finish())), "Accepted");
}

#[test]
fn dropping_a_vec_while_an_element_borrow_is_live_is_a_loan_conflict() {
    let mut c = vec_case();
    let unit = c.m.t.unit;
    let elem_ref = c.m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: c.item_ty,
    });
    let mut f = FnBuilder::new("f", &[], unit);
    let (b0, b1, b2) = (f.block(), f.block(), f.block());
    let s = f.local(c.vec_ty);
    let d = f.local(c.vec_ref);
    let r = f.local(elem_ref);
    let r2 = f.local(elem_ref);
    f.terminate(
        b0,
        call(Callee::Intrinsic(IntrinsicOp::VecNew), vec![], l(s), b1),
    );
    f.assign(
        b1,
        l(d),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s),
        },
    );
    f.terminate(
        b1,
        call(
            Callee::Intrinsic(IntrinsicOp::VecBorrow {
                mutability: Mutability::Shared,
            }),
            vec![
                copy(l(d)),
                Operand::Const(ConstValue::Int {
                    ty: IntTy::I64,
                    bits: 0,
                }),
            ],
            l(r),
            b2,
        ),
    );
    f.push(b2, InstructionKind::Drop { place: l(s) });
    // `r` is still live across the drop of `s`.
    f.assign(b2, l(r2), Rvalue::Use(copy(l(r))));
    f.terminate(b2, ret_unit());
    c.m.function(f);
    assert!(
        format!("{:?}", verdict(c.m.finish())).contains("LoanConflict"),
        "expected LoanConflict"
    );
}
