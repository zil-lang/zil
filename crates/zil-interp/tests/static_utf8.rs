//! Static UTF-8 byte slices and slice references in compile-time evaluation
//! (`zil-solve -> zil-check -> zil-interp`): empty strings, multi-byte UTF-8,
//! sub-slicing, bounds trapping, read-only enforcement, step budget metering,
//! escaping-reference rejection, array slices, and 32-bit target parity.

mod common;

use common::*;
use zil_interp::{EvalBudget, EvalError, Resource, Value, evaluate};
use zil_ir::body::*;

fn slice_u8_ref(m: &mut ModuleBuilder, mutability: Mutability) -> (TyId, TyId) {
    let u8_ty = m.int(IntTy::U8);
    let slice_ty = m.ty(TyKind::Slice(u8_ty));
    let ref_ty = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability,
        pointee: slice_ty,
    });
    (u8_ty, ref_ty)
}

#[test]
fn empty_static_utf8_len_and_bounds() {
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let usize_ty = m.int(IntTy::Usize);
    let sid = m.static_utf8(b"");

    // fn empty_len() -> usize { "".len() }
    let mut f_len = FnBuilder::new("empty_len", &[], usize_ty);
    let s = f_len.local(slice_ref);
    let out = f_len.local(usize_ty);
    let b = f_len.block();
    f_len.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_len.assign(b, l(out), Rvalue::Len(l(s).deref()));
    f_len.terminate(b, ret(out));
    let len_fn = m.function(f_len);

    // fn empty_idx(i: usize) -> u8 { ""[i] }
    let mut f_idx = FnBuilder::new("empty_idx", &[usize_ty], u8_ty);
    let s = f_idx.local(slice_ref);
    let out = f_idx.local(u8_ty);
    let b = f_idx.block();
    f_idx.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_idx.assign(
        b,
        l(out),
        Rvalue::Use(Operand::Copy(
            l(s).deref().project(Projection::Index(Local(0))),
        )),
    );
    f_idx.terminate(b, ret(out));
    let idx_fn = m.function(f_idx);

    // fn empty_subslice(lo: usize, hi: usize) -> usize { ""[lo..hi]^.len() }
    let mut f_sub = FnBuilder::new("empty_subslice", &[usize_ty, usize_ty], usize_ty);
    let s = f_sub.local(slice_ref);
    let sub = f_sub.local(slice_ref);
    let out = f_sub.local(usize_ty);
    let b = f_sub.block();
    f_sub.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_sub.assign(
        b,
        l(sub),
        Rvalue::SliceRef {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s).deref(),
            start: Some(cp(Local(0))),
            end: Some(cp(Local(1))),
        },
    );
    f_sub.assign(b, l(out), Rvalue::Len(l(sub).deref()));
    f_sub.terminate(b, ret(out));
    let sub_fn = m.function(f_sub);

    let vm = m.verify();
    assert_eq!(eval(&vm, len_fn, vec![]), Ok(iv(IntTy::Usize, 0)));
    assert!(is_trap(
        &eval(&vm, idx_fn, vec![iv(IntTy::Usize, 0)]),
        TrapKind::Bounds
    ));
    assert_eq!(
        eval(&vm, sub_fn, vec![iv(IntTy::Usize, 0), iv(IntTy::Usize, 0)]),
        Ok(iv(IntTy::Usize, 0))
    );
    assert!(is_trap(
        &eval(&vm, sub_fn, vec![iv(IntTy::Usize, 0), iv(IntTy::Usize, 1)]),
        TrapKind::Bounds
    ));
}

#[test]
fn multibyte_utf8_bytes_helper_call_and_element_ref() {
    // Mixed UTF-8: "a中🚀" -> [97, 228, 184, 173, 240, 159, 154, 128] (8 bytes)
    let raw = "a中🚀".as_bytes();
    assert_eq!(raw, &[97, 228, 184, 173, 240, 159, 154, 128]);

    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let u8_ref = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: u8_ty,
    });
    let usize_ty = m.int(IntTy::Usize);
    let sid = m.static_utf8(raw);

    // fn read_via_ref(s: [u8]^, i: usize) -> u8 { let p: u8^ = s[i]^; p.* }
    let mut helper = FnBuilder::new("read_via_ref", &[slice_ref, usize_ty], u8_ty);
    let p = helper.local(u8_ref);
    let out = helper.local(u8_ty);
    let b = helper.block();
    helper.assign(
        b,
        l(p),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(Local(0)).deref().project(Projection::Index(Local(1))),
        },
    );
    helper.assign(b, l(out), Rvalue::Use(Operand::Copy(l(p).deref())));
    helper.terminate(b, ret(out));
    let helper_id = m.function(helper);

    // fn entry(i: usize) -> u8 { read_via_ref("a中🚀", i) }
    let mut entry = FnBuilder::new("entry", &[usize_ty], u8_ty);
    let s = entry.local(slice_ref);
    let out = entry.local(u8_ty);
    let (b0, b1) = (entry.block(), entry.block());
    entry.assign(b0, l(s), Rvalue::StaticUtf(sid));
    entry.terminate(
        b0,
        Terminator::Call {
            callee: Callee::Direct(helper_id),
            args: vec![cp(s), cp(Local(0))],
            dest: l(out),
            target: b1,
            cancel: None,
        },
    );
    entry.terminate(b1, ret(out));
    let entry_id = m.function(entry);

    let vm = m.verify();
    for (idx, &expected) in raw.iter().enumerate() {
        assert_eq!(
            eval(&vm, entry_id, vec![iv(IntTy::Usize, idx as i128)]),
            Ok(iv(IntTy::U8, i128::from(expected)))
        );
    }
    assert!(is_trap(
        &eval(&vm, entry_id, vec![iv(IntTy::Usize, raw.len() as i128)]),
        TrapKind::Bounds
    ));
    assert!(is_trap(
        &eval(&vm, entry_id, vec![iv(IntTy::Usize, u64::MAX as i128)]),
        TrapKind::Bounds
    ));
}

#[test]
fn nested_static_subslice_and_bounds_traps() {
    let raw = "a中🚀".as_bytes();
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let usize_ty = m.int(IntTy::Usize);
    let i64_ty = m.int(IntTy::I64);
    let sid = m.static_utf8(raw);

    // fn nested_at(i: usize) -> u8 { "a中🚀"[1..8]^[3..7]^[i] } // "🚀"[i]
    let mut f = FnBuilder::new("nested_at", &[usize_ty], u8_ty);
    let s = f.local(slice_ref);
    let sub1 = f.local(slice_ref);
    let sub2 = f.local(slice_ref);
    let out = f.local(u8_ty);
    let b = f.block();
    f.assign(b, l(s), Rvalue::StaticUtf(sid));
    f.assign(
        b,
        l(sub1),
        Rvalue::SliceRef {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s).deref(),
            start: Some(ic(IntTy::Usize, 1)),
            end: Some(ic(IntTy::Usize, 8)),
        },
    );
    f.assign(
        b,
        l(sub2),
        Rvalue::SliceRef {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(sub1).deref(),
            start: Some(ic(IntTy::Usize, 3)),
            end: Some(ic(IntTy::Usize, 7)),
        },
    );
    f.assign(
        b,
        l(out),
        Rvalue::Use(Operand::Copy(
            l(sub2).deref().project(Projection::Index(Local(0))),
        )),
    );
    f.terminate(b, ret(out));
    let nested_fn = m.function(f);

    // fn slice_signed(lo: i64, hi: i64) -> usize { "a中🚀"[lo..hi]^.len() }
    let mut f_signed = FnBuilder::new("slice_signed", &[i64_ty, i64_ty], usize_ty);
    let s = f_signed.local(slice_ref);
    let sub = f_signed.local(slice_ref);
    let out = f_signed.local(usize_ty);
    let b = f_signed.block();
    f_signed.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_signed.assign(
        b,
        l(sub),
        Rvalue::SliceRef {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s).deref(),
            start: Some(cp(Local(0))),
            end: Some(cp(Local(1))),
        },
    );
    f_signed.assign(b, l(out), Rvalue::Len(l(sub).deref()));
    f_signed.terminate(b, ret(out));
    let signed_fn = m.function(f_signed);

    let vm = m.verify();
    for (idx, &expected) in "🚀".as_bytes().iter().enumerate() {
        assert_eq!(
            eval(&vm, nested_fn, vec![iv(IntTy::Usize, idx as i128)]),
            Ok(iv(IntTy::U8, i128::from(expected)))
        );
    }
    assert!(is_trap(
        &eval(&vm, nested_fn, vec![iv(IntTy::Usize, 4)]),
        TrapKind::Bounds
    ));
    assert_eq!(
        eval(&vm, signed_fn, vec![iv(IntTy::I64, 1), iv(IntTy::I64, 4)]),
        Ok(iv(IntTy::Usize, 3))
    );
    assert!(is_trap(
        &eval(&vm, signed_fn, vec![iv(IntTy::I64, -1), iv(IntTy::I64, 2)]),
        TrapKind::Bounds
    ));
    assert!(is_trap(
        &eval(&vm, signed_fn, vec![iv(IntTy::I64, 5), iv(IntTy::I64, 3)]),
        TrapKind::Bounds
    ));
    assert!(is_trap(
        &eval(&vm, signed_fn, vec![iv(IntTy::I64, 0), iv(IntTy::I64, 9)]),
        TrapKind::Bounds
    ));
}

#[test]
fn array_slice_shared_and_exclusive_mutation() {
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_mut) = slice_u8_ref(&mut m, Mutability::Exclusive);
    let usize_ty = m.int(IntTy::Usize);
    let arr_ty = m.ty(TyKind::Array {
        element: u8_ty,
        length: 4,
    });
    let unit = m.ty(TyKind::Unit);

    // fn mutate_slice(s: [u8]~) { s[0] = 99u8; swap(s[0], s[1]); }
    let mut mutator = FnBuilder::new("mutate_slice", &[slice_mut], unit);
    let i0 = mutator.local(usize_ty);
    let i1 = mutator.local(usize_ty);
    let b = mutator.block();
    mutator.assign(b, l(i0), Rvalue::Use(ic(IntTy::Usize, 0)));
    mutator.assign(b, l(i1), Rvalue::Use(ic(IntTy::Usize, 1)));
    mutator.assign(
        b,
        l(Local(0)).deref().project(Projection::Index(i0)),
        Rvalue::Use(ic(IntTy::U8, 99)),
    );
    mutator.push(
        b,
        InstructionKind::Swap {
            left: l(Local(0)).deref().project(Projection::Index(i0)),
            right: l(Local(0)).deref().project(Projection::Index(i1)),
        },
    );
    mutator.terminate(
        b,
        Terminator::Return {
            value: Operand::Const(ConstValue::Unit),
        },
    );
    let mutator_id = m.function(mutator);

    // fn run() -> [u8; 4] { var a = [1, 2, 3, 4]; mutate_slice(a[1..3]~); a }
    let mut f = FnBuilder::new("run", &[], arr_ty);
    let a = f.local(arr_ty);
    let sub = f.local(slice_mut);
    let u = f.local(unit);
    let (b0, b1) = (f.block(), f.block());
    f.assign(
        b0,
        l(a),
        Rvalue::Aggregate {
            kind: AggregateKind::Array { element: u8_ty },
            operands: vec![
                ic(IntTy::U8, 1),
                ic(IntTy::U8, 2),
                ic(IntTy::U8, 3),
                ic(IntTy::U8, 4),
            ],
        },
    );
    f.assign(
        b0,
        l(sub),
        Rvalue::SliceRef {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            place: l(a),
            start: Some(ic(IntTy::Usize, 1)),
            end: Some(ic(IntTy::Usize, 3)),
        },
    );
    f.terminate(
        b0,
        Terminator::Call {
            callee: Callee::Direct(mutator_id),
            args: vec![mv(sub)],
            dest: l(u),
            target: b1,
            cancel: None,
        },
    );
    f.terminate(b1, Terminator::Return { value: mv(a) });
    let run_id = m.function(f);

    let vm = m.verify();
    assert_eq!(
        eval(&vm, run_id, vec![]),
        Ok(Value::Aggregate {
            ty: arr_ty,
            variant: None,
            fields: vec![
                iv(IntTy::U8, 1),
                iv(IntTy::U8, 3),
                iv(IntTy::U8, 99),
                iv(IntTy::U8, 4),
            ],
        })
    );
}

#[test]
fn static_utf8_loop_scan_respects_exact_step_budget() {
    let raw = "中🚀abc".as_bytes();
    let expected_sum: i128 = raw.iter().map(|&b| i128::from(b)).sum();

    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let usize_ty = m.int(IntTy::Usize);
    let u64_ty = m.int(IntTy::U64);
    let bool_ty = m.ty(TyKind::Bool);
    let sid = m.static_utf8(raw);

    let mut f = FnBuilder::new("sum_bytes", &[], u64_ty);
    let s = f.local(slice_ref);
    let n = f.local(usize_ty);
    let i = f.local(usize_ty);
    let acc = f.local(u64_ty);
    let cond = f.local(bool_ty);
    let byte = f.local(u8_ty);
    let wide = f.local(u64_ty);
    let (b0, head, body, exit) = (f.block(), f.block(), f.block(), f.block());
    f.assign(b0, l(s), Rvalue::StaticUtf(sid));
    f.assign(b0, l(n), Rvalue::Len(l(s).deref()));
    f.assign(b0, l(i), Rvalue::Use(ic(IntTy::Usize, 0)));
    f.assign(b0, l(acc), Rvalue::Use(ic(IntTy::U64, 0)));
    f.terminate(b0, goto(head));
    f.assign(
        head,
        l(cond),
        Rvalue::Binary {
            op: BinOp::Lt,
            lhs: cp(i),
            rhs: cp(n),
        },
    );
    f.terminate(
        head,
        Terminator::Switch {
            discr: cp(cond),
            arms: vec![(1, body)],
            otherwise: exit,
        },
    );
    f.assign(
        body,
        l(byte),
        Rvalue::Use(Operand::Copy(l(s).deref().project(Projection::Index(i)))),
    );
    f.assign(
        body,
        l(wide),
        Rvalue::Convert {
            operand: cp(byte),
            to: u64_ty,
        },
    );
    f.assign(
        body,
        l(acc),
        Rvalue::Binary {
            op: BinOp::Add,
            lhs: cp(acc),
            rhs: cp(wide),
        },
    );
    f.assign(
        body,
        l(i),
        Rvalue::Binary {
            op: BinOp::Add,
            lhs: cp(i),
            rhs: ic(IntTy::Usize, 1),
        },
    );
    f.terminate(body, goto(head));
    f.terminate(exit, ret(acc));
    let id = m.function(f);

    let vm = m.verify();
    // b0: 4 assigns + goto = 5
    // per byte: head (1 + switch = 2) + body (4 + goto = 5) = 7
    // final head (2) + exit return (1) = 3
    let exact_steps = 5 + (raw.len() as u64) * 7 + 3;
    assert_eq!(
        evaluate(
            &vm,
            id,
            vec![],
            EvalBudget {
                steps: exact_steps,
                call_depth: 1
            }
        ),
        Ok(iv(IntTy::U64, expected_sum))
    );
    assert_eq!(
        evaluate(
            &vm,
            id,
            vec![],
            EvalBudget {
                steps: exact_steps - 1,
                call_depth: 1
            }
        ),
        Err(EvalError::ResourceLimit {
            resource: Resource::Steps
        })
    );
}

#[test]
fn writing_static_utf8_via_unsafe_raw_ptr_cast_is_rejected() {
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let usize_ty = m.int(IntTy::Usize);
    let raw_r = m.ty(TyKind::RawPtr {
        write: false,
        pointee: u8_ty,
    });
    let raw_w = m.ty(TyKind::RawPtr {
        write: true,
        pointee: u8_ty,
    });
    let unit = m.ty(TyKind::Unit);
    let sid = m.static_utf8("中".as_bytes());

    // Write attempt via `unsafe { let p = s[0].^& as u8~&; p.* = 0u8; }`
    let mut f_write = FnBuilder::new("write_static", &[], unit);
    let s = f_write.local(slice_ref);
    let idx = f_write.local(usize_ty);
    let rp = f_write.local(raw_r);
    let wp = f_write.local(raw_w);
    let b = f_write.block();
    f_write.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_write.assign(b, l(idx), Rvalue::Use(ic(IntTy::Usize, 0)));
    f_write.push(b, InstructionKind::UnsafeEnter);
    f_write.assign(
        b,
        l(rp),
        Rvalue::AddrOf {
            write: false,
            place: l(s).deref().project(Projection::Index(idx)),
        },
    );
    f_write.assign(
        b,
        l(wp),
        Rvalue::PtrCast {
            operand: cp(rp),
            to: raw_w,
        },
    );
    f_write.assign(b, l(wp).deref(), Rvalue::Use(ic(IntTy::U8, 0)));
    f_write.push(b, InstructionKind::UnsafeExit);
    f_write.terminate(
        b,
        Terminator::Return {
            value: Operand::Const(ConstValue::Unit),
        },
    );
    let write_fn = m.function(f_write);

    // Self-swap attempt via `unsafe { let p = s[0].^& as u8~&; swap(p.*, p.*); }`
    let mut f_swap = FnBuilder::new("swap_static", &[], unit);
    let s = f_swap.local(slice_ref);
    let idx = f_swap.local(usize_ty);
    let rp = f_swap.local(raw_r);
    let wp = f_swap.local(raw_w);
    let b = f_swap.block();
    f_swap.assign(b, l(s), Rvalue::StaticUtf(sid));
    f_swap.assign(b, l(idx), Rvalue::Use(ic(IntTy::Usize, 0)));
    f_swap.push(b, InstructionKind::UnsafeEnter);
    f_swap.assign(
        b,
        l(rp),
        Rvalue::AddrOf {
            write: false,
            place: l(s).deref().project(Projection::Index(idx)),
        },
    );
    f_swap.assign(
        b,
        l(wp),
        Rvalue::PtrCast {
            operand: cp(rp),
            to: raw_w,
        },
    );
    f_swap.push(
        b,
        InstructionKind::Swap {
            left: l(wp).deref(),
            right: l(wp).deref(),
        },
    );
    f_swap.push(b, InstructionKind::UnsafeExit);
    f_swap.terminate(
        b,
        Terminator::Return {
            value: Operand::Const(ConstValue::Unit),
        },
    );
    let swap_fn = m.function(f_swap);

    let vm = m.verify();
    assert_eq!(
        eval(&vm, write_fn, vec![]),
        Err(EvalError::Unsupported {
            what: "write to read-only static UTF-8 data",
            function: write_fn,
        })
    );
    assert_eq!(
        eval(&vm, swap_fn, vec![]),
        Err(EvalError::Unsupported {
            what: "write to read-only static UTF-8 data",
            function: swap_fn,
        })
    );
}

#[test]
fn escaping_static_utf8_ref_is_rejected() {
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let u8_ref = m.ty(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: u8_ty,
    });
    let usize_ty = m.int(IntTy::Usize);
    let i64_ty = m.int(IntTy::I64);
    let pair_ty = m.ty(TyKind::Tuple(vec![i64_ty, slice_ref]));
    let sid = m.static_utf8("中".as_bytes());

    // Direct escape: fn f() -> [u8]^ { "中" }
    let mut f1 = FnBuilder::new("escape_slice", &[], slice_ref);
    let s = f1.local(slice_ref);
    let b = f1.block();
    f1.assign(b, l(s), Rvalue::StaticUtf(sid));
    f1.terminate(b, ret(s));
    let id1 = m.function(f1);

    // Aggregate escape: fn g() -> (i64, [u8]^) { (1, "中") }
    let mut f2 = FnBuilder::new("escape_tuple", &[], pair_ty);
    let s = f2.local(slice_ref);
    let out = f2.local(pair_ty);
    let b = f2.block();
    f2.assign(b, l(s), Rvalue::StaticUtf(sid));
    f2.assign(
        b,
        l(out),
        Rvalue::Aggregate {
            kind: AggregateKind::Tuple,
            operands: vec![ic(IntTy::I64, 1), cp(s)],
        },
    );
    f2.terminate(b, ret(out));
    let id2 = m.function(f2);

    // Element ref escape: fn h() -> u8^ { "中"[0]^ }
    let mut f3 = FnBuilder::new("escape_elem", &[], u8_ref);
    let s = f3.local(slice_ref);
    let idx = f3.local(usize_ty);
    let p = f3.local(u8_ref);
    let b = f3.block();
    f3.assign(b, l(s), Rvalue::StaticUtf(sid));
    f3.assign(b, l(idx), Rvalue::Use(ic(IntTy::Usize, 0)));
    f3.assign(
        b,
        l(p),
        Rvalue::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            place: l(s).deref().project(Projection::Index(idx)),
        },
    );
    f3.terminate(b, ret(p));
    let id3 = m.function(f3);

    let vm = m.verify();
    assert_eq!(eval(&vm, id1, vec![]), Err(EvalError::EscapingRef));
    assert_eq!(eval(&vm, id2, vec![]), Err(EvalError::EscapingRef));
    assert_eq!(eval(&vm, id3, vec![]), Err(EvalError::EscapingRef));
}

#[test]
fn static_utf8_works_on_32bit_target() {
    let mut m = ModuleBuilder::new();
    let (u8_ty, slice_ref) = slice_u8_ref(&mut m, Mutability::Shared);
    let usize_ty = m.int(IntTy::Usize);
    let sid = m.static_utf8("中".as_bytes());

    let mut f = FnBuilder::new("len_and_last", &[], u8_ty);
    let s = f.local(slice_ref);
    let n = f.local(usize_ty);
    let idx = f.local(usize_ty);
    let out = f.local(u8_ty);
    let b = f.block();
    f.assign(b, l(s), Rvalue::StaticUtf(sid));
    f.assign(b, l(n), Rvalue::Len(l(s).deref()));
    f.assign(
        b,
        l(idx),
        Rvalue::Binary {
            op: BinOp::Sub,
            lhs: cp(n),
            rhs: Operand::Const(ConstValue::Int {
                ty: IntTy::Usize,
                bits: 1,
            }),
        },
    );
    f.assign(
        b,
        l(out),
        Rvalue::Use(Operand::Copy(l(s).deref().project(Projection::Index(idx)))),
    );
    f.terminate(b, ret(out));
    let id = m.function(f);

    let vm = m.verify_for_target(zil_base::ResolvedTarget::Wasm32Unknown);
    assert_eq!(eval(&vm, id, vec![]), Ok(iv(IntTy::U8, 173)));
}
