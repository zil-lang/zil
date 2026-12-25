//! Independent checker (`zil-check`) forged Body IR rejection tests for raw
//! pointers and `unsafe` block discipline:
//! 1. Raw pointer dereference outside `unsafe` (forged by stripping `UnsafeEnter`/`UnsafeExit`)
//! 2. Write through read-only `T^&` even inside `unsafe` (forged `RawPtr { write: false }` write)
//! 3. `Rvalue::PtrAdd` outside `unsafe`
//! 4. Unsafe `Rvalue::PtrCast` (`T^& -> T~&`) outside `unsafe`
//! 5. Unbalanced `UnsafeEnter` without matching `UnsafeExit` at `Return`

use zil_check::{CheckBudget, check_module};
use zil_ir::body::{InstructionKind, Module, Place, Projection, Rvalue, TyKind};
use zil_solve::{Budget as SolveBudget, solve_module};

fn strip_unsafe_markers(module: &mut Module) {
    for func in &mut module.functions {
        for block in &mut func.body.blocks {
            block.instructions.retain(|inst| {
                !matches!(
                    inst.kind,
                    InstructionKind::UnsafeEnter | InstructionKind::UnsafeExit
                )
            });
        }
    }
}

#[test]
fn forged_raw_deref_outside_unsafe_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    let x: i32 = 7;
    let p: i32^& = x.^&;
    var out: i32 = 0;
    unsafe { out = p.*; }
    return out;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_raw_deref.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");
    strip_unsafe_markers(&mut lowered.module);
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject raw deref outside unsafe");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("raw pointer dereference requires an `unsafe` block"),
        "unexpected error: {msg}"
    );
}

#[test]
fn forged_write_through_readonly_raw_ptr_inside_unsafe_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    var x: i32 = 7;
    let p: i32~& = x.~&;
    unsafe { p.* = 9; }
    return x;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_ro_write.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");
    // Forge the type of `p` from `RawPtr { write: true }` to `RawPtr { write: false }`!
    let mut patched = false;
    for func in &mut lowered.module.functions {
        for (li, local) in func.body.locals.iter_mut().enumerate() {
            let local_id = zil_ir::body::Local::from_index(li);
            if let TyKind::RawPtr {
                write: true,
                pointee,
            } = *lowered.module.tys.get(local.ty).expect("local ty")
            {
                let ro_ty = lowered.module.tys.intern(TyKind::RawPtr {
                    write: false,
                    pointee,
                });
                local.ty = ro_ty;
                // Also patch AddrOf Rvalues targeting this local so typing matches ro_ty
                for block in &mut func.body.blocks {
                    for inst in &mut block.instructions {
                        if let InstructionKind::Assign {
                            dest:
                                Place {
                                    root: tgt,
                                    projections,
                                },
                            value: Rvalue::AddrOf { write, .. },
                        } = &mut inst.kind
                            && *tgt == zil_ir::body::PlaceRoot::Local(local_id)
                            && projections.is_empty()
                        {
                            *write = false;
                        }
                    }
                }
                patched = true;
            }
        }
    }
    assert!(patched, "expected to patch a writable raw pointer local");
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject writing through read-only raw pointer T^&");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("RawRead")
            || msg.contains("immutable")
            || msg.contains("read-only")
            || msg.contains("TypeError")
            || msg.contains("Write"),
        "expected read-only write rejection, got: {msg}"
    );
}

#[test]
fn forged_ptr_add_outside_unsafe_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    let arr: [i32; 2] = [1, 2];
    let p: i32^& = arr[0].^&;
    var q: i32^& = p;
    unsafe { q = p.add(1); }
    return i32(q.addr());
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_ptr_add.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");
    strip_unsafe_markers(&mut lowered.module);
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject PtrAdd outside unsafe");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("raw pointer offset requires an `unsafe` block"),
        "unexpected error: {msg}"
    );
}

#[test]
fn forged_unsafe_ptr_cast_outside_unsafe_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    let x: i32 = 1;
    let p: i32^& = x.^&;
    var q: i32~& = p.cast_mut();
    return i32(q.addr());
}
"#;
    // Construct valid unsafe source first so it lowers cleanly, then strip UnsafeEnter/UnsafeExit.
    let _ = src;
    let valid_src = r#"
fn main() -> i32 {
    var x: i32 = 1;
    let p: i32^& = x.^&;
    var q: i32~& = x.~&;
    unsafe { q = p.cast_mut(); }
    return i32(q.addr());
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_ptr_cast.zil", valid_src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");
    strip_unsafe_markers(&mut lowered.module);
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject T^& -> T~& PtrCast outside unsafe");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("unsafe raw pointer conversion requires an `unsafe` block"),
        "unexpected error: {msg}"
    );
}

#[test]
fn forged_unbalanced_unsafe_enter_is_rejected_by_checker() {
    let src = r#"
fn main() -> i32 {
    let x: i32 = 7;
    let p: i32^& = x.^&;
    var out: i32 = 0;
    unsafe { out = p.*; }
    return out;
}
"#;
    let mut lowered = zil_typeck::lower_source("forged_unbalanced.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 100_000 }).expect("solves");
    let mut removed_exit = false;
    for func in &mut lowered.module.functions {
        for block in &mut func.body.blocks {
            let before = block.instructions.len();
            block
                .instructions
                .retain(|inst| !matches!(inst.kind, InstructionKind::UnsafeExit));
            if block.instructions.len() < before {
                removed_exit = true;
            }
        }
    }
    assert!(removed_exit, "expected to strip an UnsafeExit instruction");
    let _ = Projection::Deref;
    let err = check_module(lowered.module, &cert, CheckBudget { steps: 100_000 })
        .expect_err("checker must reject unbalanced UnsafeEnter at return");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("unbalanced `unsafe` block") || msg.contains("mismatched `unsafe` depth"),
        "unexpected error: {msg}"
    );
}
