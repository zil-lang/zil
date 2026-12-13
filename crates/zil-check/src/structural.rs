//! Structural module checks: `Drop` binding uniqueness and `dyn Trait` vtable authorization.

use zil_ir::body::{AdtId, AdtKind, FnId, FnRole, Module, TyKind};

use crate::{CheckError, CheckErrorKind};

/// `impl Drop` bindings (`_zil_design.md` §7): each cleanup entry belongs
/// to a resource declared with a user drop, takes exactly that resource's
/// descriptor and returns unit; every such resource has exactly one entry.
pub(crate) fn check_drop_bindings(module: &Module) -> Result<(), CheckError> {
    let tys = &module.tys;
    let fail = |i: usize, reason| CheckError {
        function: FnId::from_index(i),
        kind: CheckErrorKind::DropBinding(reason),
    };
    let mut bound: Vec<AdtId> = Vec::new();
    for (i, f) in module.functions.iter().enumerate() {
        let FnRole::Drop(adt) = f.sig.role else {
            continue;
        };
        let def = tys.get_adt(adt).ok_or(fail(i, "unknown resource"))?;
        let allows_drop = matches!(def.kind, AdtKind::Resource | AdtKind::Record) && def.user_drop;
        if !allows_drop {
            return Err(fail(i, "cleanup entry of a type without a user drop"));
        }
        if def.type_params != 0 || def.region_params != 0 || f.sig.type_params != 0 {
            return Err(fail(i, "generic cleanup entry"));
        }
        let param_ok = match f.sig.params.as_slice() {
            [p] => match (def.kind, tys.get(*p)) {
                (AdtKind::Resource, Some(TyKind::Desc(payload))) => {
                    matches!(tys.get(*payload), Some(TyKind::Adt { adt: a, .. }) if *a == adt)
                }
                (
                    AdtKind::Record,
                    Some(TyKind::Ref {
                        mutability: zil_ir::body::Mutability::Exclusive,
                        pointee,
                        ..
                    }),
                ) => {
                    matches!(tys.get(*pointee), Some(TyKind::Adt { adt: a, .. }) if *a == adt)
                }
                _ => false,
            },
            _ => false,
        };
        if !param_ok || !matches!(tys.get(f.sig.result), Some(TyKind::Unit)) {
            return Err(fail(
                i,
                if def.kind == AdtKind::Record {
                    "cleanup entry signature is not fn(&mut Self)"
                } else {
                    "cleanup entry signature is not fn(Desc<R>)"
                },
            ));
        }
        if bound.contains(&adt) {
            return Err(fail(i, "resource bound to two cleanup entries"));
        }
        bound.push(adt);
    }
    for a in 0..tys.adt_count() {
        let adt = AdtId::from_index(a);
        let def = tys.adt(adt);
        if matches!(def.kind, AdtKind::Resource | AdtKind::Record)
            && def.user_drop
            && !bound.contains(&adt)
        {
            return Err(fail(0, "resource with a user drop has no cleanup entry"));
        }
    }
    Ok(())
}

/// Verifies every concrete `dyn Trait` vtable implementation against its
/// declared `DynDef` slots, implementation identity (`FnRole::DynSlotImpl`),
/// and synchronous effect contract so a forged wire module cannot substitute
/// an unrelated same-signature `FnRole::Normal` function or unauthorized effect.
pub(crate) fn check_dyn_impls(module: &Module) -> Result<(), CheckError> {
    let tys = &module.tys;
    let fail = |f: FnId, reason: &'static str| CheckError {
        function: f,
        kind: CheckErrorKind::CertificateShape(reason),
    };
    let mut seen: Vec<(zil_ir::body::DynId, zil_ir::body::TyId)> = Vec::new();
    let mut bound_fns: Vec<FnId> = Vec::new();
    for dimpl in &module.dyn_impls {
        let def = tys
            .get_dyn(dimpl.dyn_id)
            .ok_or_else(|| fail(FnId(0), "dyn impl references unknown DynId"))?;
        if tys.get(dimpl.concrete_ty).is_none() {
            return Err(fail(FnId(0), "dyn impl references unknown concrete type"));
        }
        let key = (dimpl.dyn_id, dimpl.concrete_ty);
        if seen.contains(&key) {
            return Err(fail(FnId(0), "duplicate dyn impl for (DynId, concrete_ty)"));
        }
        seen.push(key);
        if dimpl.methods.len() != def.slots.len() {
            return Err(fail(FnId(0), "dyn impl method count does not match slots"));
        }
        for (slot_idx, (slot, &fn_id)) in def.slots.iter().zip(&dimpl.methods).enumerate() {
            let func = module
                .functions
                .get(fn_id.index())
                .ok_or_else(|| fail(fn_id, "dyn impl method FnId out of bounds"))?;
            let expected_role = FnRole::DynSlotImpl {
                dyn_id: dimpl.dyn_id,
                concrete_ty: dimpl.concrete_ty,
                slot: slot_idx as u32,
            };
            if func.sig.role != expected_role {
                return Err(fail(
                    fn_id,
                    "dyn impl method lacks matching FnRole::DynSlotImpl authorization",
                ));
            }
            if func.sig.type_params != 0 {
                return Err(fail(fn_id, "dyn impl method cannot be generic"));
            }
            if func.sig.params.len() != 1 + slot.params.len() {
                return Err(fail(fn_id, "dyn impl method arity mismatch"));
            }
            let recv_ty = func.sig.params[0];
            let recv_ok = match slot.receiver {
                Some(want_mut) => matches!(
                    tys.get(recv_ty),
                    Some(TyKind::Ref { mutability, pointee, .. })
                        if *mutability == want_mut
                            && tys.same_erased_region(*pointee, dimpl.concrete_ty)
                ),
                None => tys.same_erased_region(recv_ty, dimpl.concrete_ty),
            };
            if !recv_ok {
                return Err(fail(fn_id, "dyn impl method receiver type mismatch"));
            }
            if !func.sig.params[1..]
                .iter()
                .zip(&slot.params)
                .all(|(a, b)| tys.same_erased_region(*a, *b))
            {
                return Err(fail(fn_id, "dyn impl method parameter type mismatch"));
            }
            if !tys.same_erased_region(func.sig.result, slot.result) {
                return Err(fail(fn_id, "dyn impl method return type mismatch"));
            }
            if bound_fns.contains(&fn_id) {
                return Err(fail(fn_id, "dyn impl method bound to multiple slots"));
            }
            bound_fns.push(fn_id);
        }
    }
    // Every FnRole::DynSlotImpl function in the module must be uniquely bound by a DynImpl.
    for (i, func) in module.functions.iter().enumerate() {
        if matches!(func.sig.role, FnRole::DynSlotImpl { .. }) {
            let fid = FnId::from_index(i);
            if !bound_fns.contains(&fid) {
                return Err(fail(
                    fid,
                    "orphan FnRole::DynSlotImpl not referenced by DynImpl",
                ));
            }
        }
    }
    zil_semantics::check_dyn_impl_region_contract(module)
        .map_err(|(fid, reason)| fail(fid, reason))?;
    Ok(())
}

/// Independently verifies that every raw-pointer dereference (`DerefBase::RawRead` /
/// `DerefBase::RawWrite`), pointer offset (`Rvalue::PtrAdd`), and unsafe pointer
/// conversion (`ptr_cast_requires_unsafe == Some(true)`) occurs inside a balanced
/// `UnsafeEnter`/`UnsafeExit` region (`zil_scope.md §4.4`).
pub(crate) fn check_unsafe_raw_pointer_ops(module: &Module) -> Result<(), CheckError> {
    use zil_ir::body::{
        DerefBase, InstructionKind, Operand, Rvalue, Terminator, ptr_cast_requires_unsafe,
        type_place,
    };
    let tys = &module.tys;
    let fail = |f: FnId, reason: &'static str| CheckError {
        function: f,
        kind: CheckErrorKind::CertificateShape(reason),
    };
    for (fi, func) in module.functions.iter().enumerate() {
        let fid = FnId::from_index(fi);
        let body = &func.body;
        if body.blocks.is_empty() {
            continue;
        }
        let cx = body.cx(tys);
        let mut entry_depth: Vec<Option<u32>> = vec![None; body.blocks.len()];
        entry_depth[0] = Some(0);
        let mut worklist = vec![0usize];
        while let Some(bi) = worklist.pop() {
            let mut depth = entry_depth[bi].unwrap_or(0);
            let block = &body.blocks[bi];
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::UnsafeEnter => {
                        depth = depth
                            .checked_add(1)
                            .ok_or_else(|| fail(fid, "unsafe block nesting overflow"))?;
                    }
                    InstructionKind::UnsafeExit => {
                        depth = depth
                            .checked_sub(1)
                            .ok_or_else(|| fail(fid, "unmatched UnsafeExit instruction"))?;
                    }
                    InstructionKind::Assign { .. }
                    | InstructionKind::Drop { .. }
                    | InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::RegisterDefer { .. } => {}
                }
                for acc in inst.kind.accesses() {
                    if let Ok(typing) = type_place(&acc.place, &cx)
                        && (typing.derefs.contains(&DerefBase::RawRead)
                            || typing.derefs.contains(&DerefBase::RawWrite))
                        && depth == 0
                    {
                        return Err(fail(
                            fid,
                            "raw pointer dereference requires an `unsafe` block",
                        ));
                    }
                }
                if let InstructionKind::Assign { value, .. } = &inst.kind {
                    match value {
                        Rvalue::PtrAdd { .. } if depth == 0 => {
                            return Err(fail(fid, "raw pointer offset requires an `unsafe` block"));
                        }
                        Rvalue::PtrCast { operand, to } if depth == 0 => {
                            let from = match operand {
                                Operand::Copy(p) | Operand::Move(p) => {
                                    type_place(p, &cx).ok().map(|t| t.ty())
                                }
                                Operand::Const(_) | Operand::Pooled(_) => None,
                            };
                            if let Some(from_ty) = from
                                && ptr_cast_requires_unsafe(tys, from_ty, *to) == Some(true)
                            {
                                return Err(fail(
                                    fid,
                                    "unsafe raw pointer conversion requires an `unsafe` block",
                                ));
                            }
                        }
                        Rvalue::Use(_)
                        | Rvalue::Ref { .. }
                        | Rvalue::SliceRef { .. }
                        | Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::Describe { .. }
                        | Rvalue::Aggregate { .. }
                        | Rvalue::ErrorUnion { .. }
                        | Rvalue::Unary { .. }
                        | Rvalue::Binary { .. }
                        | Rvalue::Convert { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::FnRef(_)
                        | Rvalue::ForeignFnRef(_)
                        | Rvalue::StaticUtf(_) => {}
                    }
                }
            }
            for acc in block.terminator.accesses() {
                if let Ok(typing) = type_place(&acc.place, &cx)
                    && (typing.derefs.contains(&DerefBase::RawRead)
                        || typing.derefs.contains(&DerefBase::RawWrite))
                    && depth == 0
                {
                    return Err(fail(
                        fid,
                        "raw pointer dereference requires an `unsafe` block",
                    ));
                }
            }
            if matches!(block.terminator, Terminator::Return { .. }) && depth != 0 {
                return Err(fail(fid, "unbalanced `unsafe` block at function return"));
            }
            for (_, target) in block.terminator.edges() {
                let ti = target.index();
                if ti >= body.blocks.len() {
                    continue;
                }
                match entry_depth[ti] {
                    None => {
                        entry_depth[ti] = Some(depth);
                        worklist.push(ti);
                    }
                    Some(prev) if prev != depth => {
                        return Err(fail(
                            fid,
                            "mismatched `unsafe` depth across control-flow join",
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    Ok(())
}
