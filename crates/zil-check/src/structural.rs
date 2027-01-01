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
        let allows_drop = def.kind == AdtKind::Record && def.user_drop;
        if !allows_drop {
            return Err(fail(i, "cleanup entry of a type without a user drop"));
        }
        if def.type_params != 0 || f.sig.type_params != 0 {
            return Err(fail(i, "generic cleanup entry"));
        }
        let param_ok = match f.sig.params.as_slice() {
            [p] => matches!(
                tys.get(*p),
                Some(TyKind::Ref {
                    mutability: zil_ir::body::Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(tys.get(*pointee), Some(TyKind::Adt { adt: a, .. }) if *a == adt)
            ),
            _ => false,
        };
        if !param_ok || !matches!(tys.get(f.sig.result), Some(TyKind::Unit)) {
            return Err(fail(i, "cleanup entry signature is not fn(Self~)"));
        }
        if bound.contains(&adt) {
            return Err(fail(i, "resource bound to two cleanup entries"));
        }
        bound.push(adt);
    }
    for a in 0..tys.adt_count() {
        let adt = AdtId::from_index(a);
        let def = tys.adt(adt);
        if let Some(al) = def.min_align
            && (al == 0 || !al.is_power_of_two() || al > (1 << 29))
        {
            return Err(fail(
                0,
                "ADT min_align must be a positive power of two <= 536870912",
            ));
        }
        if def.kind == AdtKind::Record && def.user_drop && !bound.contains(&adt) {
            return Err(fail(0, "resource with a user drop has no cleanup entry"));
        }
    }
    Ok(())
}

/// `impl Linear` bindings (`zil_scope.md §5.1`): each `FnRole::Abandon(adt)` entry
/// belongs to an ADT declared `is_linear`, takes `self: Self` and returns unit;
/// every explicitly linear ADT has exactly one abandon entry.
pub(crate) fn check_abandon_bindings(module: &Module) -> Result<(), CheckError> {
    let tys = &module.tys;
    let fail = |i: usize, reason| CheckError {
        function: FnId::from_index(i),
        kind: CheckErrorKind::DropBinding(reason),
    };
    let mut bound: Vec<AdtId> = Vec::new();
    for (i, f) in module.functions.iter().enumerate() {
        if let FnRole::LinearMethod(adt) = f.sig.role {
            let def = tys.get_adt(adt).ok_or(fail(i, "unknown linear type"))?;
            if !def.is_linear {
                return Err(fail(i, "linear method of a non-linear type"));
            }
            let first_ok = f.sig.params.first().is_some_and(
                |p| matches!(tys.get(*p), Some(TyKind::Adt { adt: a, .. }) if *a == adt),
            );
            if !first_ok {
                return Err(fail(i, "linear method first parameter is not Self"));
            }
            continue;
        }
        let FnRole::Abandon(adt) = f.sig.role else {
            continue;
        };
        let def = tys.get_adt(adt).ok_or(fail(i, "unknown linear type"))?;
        if !def.is_linear {
            return Err(fail(i, "abandon entry of a non-linear type"));
        }
        if def.type_params != 0 || def.region_params != 0 || f.sig.type_params != 0 {
            return Err(fail(i, "generic abandon entry"));
        }
        let param_ok = match f.sig.params.as_slice() {
            [p] => matches!(tys.get(*p), Some(TyKind::Adt { adt: a, .. }) if *a == adt),
            _ => false,
        };
        if !param_ok || !matches!(tys.get(f.sig.result), Some(TyKind::Unit)) {
            return Err(fail(i, "abandon entry signature is not fn(Self)"));
        }
        if bound.contains(&adt) {
            return Err(fail(i, "linear type bound to two abandon entries"));
        }
        bound.push(adt);
    }
    for a in 0..tys.adt_count() {
        let adt = AdtId::from_index(a);
        let def = tys.adt(adt);
        if def.is_linear && !bound.contains(&adt) {
            return Err(fail(0, "linear type has no abandon entry"));
        }
    }
    Ok(())
}

/// Independently verifies that `InstructionKind::Abandon` only appears on proven
/// failure-exit paths (`Err` arm of `T!E`, `None` variant of `T?`, `Trap`, `Unreachable`)
/// or inside `FnRole::Abandon` (`zil_scope.md §5.1`).
pub(crate) fn check_linear_abandon_paths(module: &Module) -> Result<(), CheckError> {
    use zil_ir::body::{AggregateKind, InstructionKind, Operand, Rvalue, Terminator, VariantIdx};
    let tys = &module.tys;
    for (fi, func) in module.functions.iter().enumerate() {
        if matches!(func.sig.role, FnRole::Abandon(_)) {
            continue;
        }
        let body = &func.body;
        let has_abandon = body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|inst| matches!(inst.kind, InstructionKind::Abandon { .. }))
        });
        if !has_abandon {
            continue;
        }
        let result_is_error_union = matches!(tys.get(body.result), Some(TyKind::ErrorUnion { .. }));
        let result_is_option = matches!(
            tys.get(body.result),
            Some(TyKind::Adt { adt, .. }) if tys.is_option_adt(*adt)
        );
        let result_ok_option_ty = match tys.get(body.result) {
            Some(TyKind::ErrorUnion { ok, .. }) if matches!(tys.get(*ok), Some(TyKind::Adt { adt, .. }) if tys.is_option_adt(*adt)) => {
                Some(*ok)
            }
            _ => None,
        };
        let n = body.blocks.len();
        let preds = body.predecessors();
        // Forward must-analysis: locals that definitely hold an `Err` (for `T!E`),
        // `Option.None` (for `T?`), or `.ok(Option.None)` (for `T?!E`) of `body.result`
        // along every path reaching a point.
        let mut fail_in: Vec<Option<std::collections::HashSet<zil_ir::body::Local>>> =
            vec![None; n];
        let mut fail_out: Vec<Option<std::collections::HashSet<zil_ir::body::Local>>> =
            vec![None; n];
        let mut changed = true;
        if n > 0 {
            fail_in[0] = Some(std::collections::HashSet::new());
        }
        while changed {
            changed = false;
            for bi in 0..n {
                let Some(mut cur) = fail_in[bi].clone() else {
                    continue;
                };
                if result_is_error_union || result_is_option {
                    for inst in &body.blocks[bi].instructions {
                        match &inst.kind {
                            InstructionKind::Assign { dest, value } => {
                                if let Some(l) = dest.as_local() {
                                    let l_ty = body.locals[l.index()].ty;
                                    let is_fail = match value {
                                        Rvalue::ErrorUnion { ok: false, .. }
                                            if result_is_error_union && l_ty == body.result =>
                                        {
                                            true
                                        }
                                        Rvalue::ErrorUnion {
                                            ok: true,
                                            value: Operand::Move(src) | Operand::Copy(src),
                                            ..
                                        } if result_ok_option_ty.is_some()
                                            && l_ty == body.result
                                            && src.as_local().is_some_and(|s| {
                                                Some(body.locals[s.index()].ty)
                                                    == result_ok_option_ty
                                                    && cur.contains(&s)
                                            }) =>
                                        {
                                            true
                                        }
                                        Rvalue::Aggregate {
                                            kind:
                                                AggregateKind::Adt {
                                                    adt,
                                                    variant: VariantIdx(0),
                                                    ..
                                                },
                                            ..
                                        } if tys.is_option_adt(*adt)
                                            && ((result_is_option && l_ty == body.result)
                                                || Some(l_ty) == result_ok_option_ty) =>
                                        {
                                            true
                                        }
                                        Rvalue::Use(Operand::Move(src) | Operand::Copy(src)) => {
                                            src.as_local().is_some_and(|s| cur.contains(&s))
                                        }
                                        Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                                        | Rvalue::Ref { .. }
                                        | Rvalue::Reserve { .. }
                                        | Rvalue::SliceRef { .. }
                                        | Rvalue::AddrOf { .. }
                                        | Rvalue::PtrCast { .. }
                                        | Rvalue::PtrAdd { .. }
                                        | Rvalue::UnsizeDyn { .. }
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
                                        | Rvalue::StaticUtf(_) => false,
                                    };
                                    if is_fail {
                                        cur.insert(l);
                                    } else {
                                        cur.remove(&l);
                                    }
                                } else if let zil_ir::body::PlaceRoot::Local(l) = dest.root {
                                    cur.remove(&l);
                                }
                            }
                            InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) => {
                                cur.remove(l);
                            }
                            InstructionKind::Drop { place }
                            | InstructionKind::Abandon { place }
                            | InstructionKind::Replace { place, .. } => {
                                if let zil_ir::body::PlaceRoot::Local(l) = place.root {
                                    cur.remove(&l);
                                }
                            }
                            InstructionKind::Swap { left, right } => {
                                if let zil_ir::body::PlaceRoot::Local(l) = left.root {
                                    cur.remove(&l);
                                }
                                if let zil_ir::body::PlaceRoot::Local(l) = right.root {
                                    cur.remove(&l);
                                }
                            }
                            InstructionKind::ScopeEnter(_)
                            | InstructionKind::ScopeExit { .. }
                            | InstructionKind::RegisterDefer { .. }
                            | InstructionKind::UnsafeEnter
                            | InstructionKind::UnsafeExit
                            | InstructionKind::SyncEnter
                            | InstructionKind::SyncExit
                            | InstructionKind::SerialEnter { .. }
                            | InstructionKind::SerialExit { .. } => {}
                        }
                    }
                    // Clear locals overwritten by Call/IndirectCall/etc. terminators before
                    // propagating to successors (note Return reads before terminator overwrite).
                }
                let mut succ_state = cur.clone();
                if let Terminator::Call { dest, .. } = &body.blocks[bi].terminator
                    && let zil_ir::body::PlaceRoot::Local(l) = dest.root
                {
                    succ_state.remove(&l);
                }
                if fail_out[bi].as_ref() != Some(&cur) {
                    fail_out[bi] = Some(cur);
                    changed = true;
                }
                for (_, succ) in body.blocks[bi].terminator.edges() {
                    let si = succ.index();
                    match &mut fail_in[si] {
                        None => {
                            fail_in[si] = Some(succ_state.clone());
                            changed = true;
                        }
                        Some(existing) => {
                            let before = existing.len();
                            existing.retain(|l| succ_state.contains(l));
                            if existing.len() != before {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        let is_failure_return = |bi: usize| -> bool {
            let Terminator::Return { value } = &body.blocks[bi].terminator else {
                return false;
            };
            if !result_is_error_union && !result_is_option {
                return false;
            }
            let Some(out) = &fail_out[bi] else {
                return false;
            };
            match value {
                Operand::Move(p) | Operand::Copy(p) => p
                    .as_local()
                    .is_some_and(|l| body.locals[l.index()].ty == body.result && out.contains(&l)),
                Operand::Const(_) | Operand::Pooled(_) => false,
            }
        };
        let mut reaches_normal_return = vec![false; n];
        let mut queue = Vec::new();
        for (bi, block) in body.blocks.iter().enumerate() {
            if matches!(block.terminator, Terminator::Return { .. }) && !is_failure_return(bi) {
                reaches_normal_return[bi] = true;
                queue.push(bi);
            }
        }
        while let Some(bi) = queue.pop() {
            for &(pred, _) in &preds[bi] {
                if !reaches_normal_return[pred.index()] {
                    reaches_normal_return[pred.index()] = true;
                    queue.push(pred.index());
                }
            }
        }
        for (bi, block) in body.blocks.iter().enumerate() {
            if reaches_normal_return[bi]
                && block
                    .instructions
                    .iter()
                    .any(|inst| matches!(inst.kind, InstructionKind::Abandon { .. }))
            {
                return Err(CheckError {
                    function: FnId::from_index(fi),
                    kind: CheckErrorKind::CertificateShape(
                        "linear abandon instruction on normal exit path",
                    ),
                });
            }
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
        for &ta in &def.trait_args {
            if tys.get(ta).is_none() {
                return Err(fail(FnId(0), "dyn def references unknown trait type arg"));
            }
        }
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
            if slot.sync_only
                && !func
                    .sig
                    .state_contracts
                    .contains(&zil_ir::body::StateContractClause::SyncOnly)
            {
                return Err(fail(
                    fn_id,
                    "`with sync` dyn slot implementation lacks SyncOnly state contract",
                ));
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
    // Every Rvalue::UnsizeDyn in every body must reference a verified DynImpl.
    for (fi, func) in module.functions.iter().enumerate() {
        let fid = FnId::from_index(fi);
        let cx = func.body.cx(tys);
        for block in &func.body.blocks {
            for inst in &block.instructions {
                if let zil_ir::body::InstructionKind::Assign {
                    value: zil_ir::body::Rvalue::UnsizeDyn { operand, to },
                    ..
                } = &inst.kind
                {
                    let from_ty = match operand {
                        zil_ir::body::Operand::Copy(p) | zil_ir::body::Operand::Move(p) => {
                            zil_ir::body::type_place(p, &cx).ok().map(|t| t.ty())
                        }
                        zil_ir::body::Operand::Const(_) | zil_ir::body::Operand::Pooled(_) => None,
                    };
                    let Some(from_ty) = from_ty else {
                        return Err(fail(fid, "dyn unsizing operand has unknown type"));
                    };
                    let Some((dyn_id, concrete_ty)) =
                        zil_ir::body::unsize_dyn_target(tys, from_ty, *to)
                    else {
                        return Err(fail(fid, "invalid dyn unsizing coercion target"));
                    };
                    if !seen
                        .iter()
                        .any(|&(d, c)| d == dyn_id && tys.same_erased_region(c, concrete_ty))
                    {
                        return Err(fail(
                            fid,
                            "dyn unsizing references concrete type without verified DynImpl",
                        ));
                    }
                }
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
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialEnter { .. }
                    | InstructionKind::SerialExit { .. }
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
                        | Rvalue::Reserve { .. }
                        | Rvalue::SliceRef { .. }
                        | Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::UnsizeDyn { .. }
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
            if let Terminator::Call {
                callee: zil_ir::body::Callee::Indirect(op),
                ..
            } = &block.terminator
                && let Some(op_ty) = match op {
                    Operand::Copy(p) | Operand::Move(p) => type_place(p, &cx).ok().map(|t| t.ty()),
                    Operand::Const(_) | Operand::Pooled(_) => None,
                }
                && let zil_ir::body::TyKind::Opaque(zil_ir::body::OpaqueTy::ForeignCallback {
                    params,
                    result,
                }) = tys.kind(op_ty)
            {
                if depth == 0 {
                    return Err(fail(
                        fid,
                        "indirect `extern \"C\"` function pointer call requires a `trust` block",
                    ));
                }
                let is_c_abi_ir = |tid: zil_ir::body::TyId| -> bool {
                    use zil_ir::body::{OpaqueTy, TyKind};
                    match tys.kind(tid) {
                        TyKind::Int(_) | TyKind::Float(_) | TyKind::RawPtr { .. } => true,
                        TyKind::Opaque(op) => match op {
                            OpaqueTy::ForeignHandle | OpaqueTy::ForeignCallback { .. } => true,
                            OpaqueTy::Vec { .. }
                            | OpaqueTy::VecIntoIter { .. }
                            | OpaqueTy::Cell { .. }
                            | OpaqueTy::SyncCell(_)
                            | OpaqueTy::Mutex { .. }
                            | OpaqueTy::MutexGuard { .. }
                            | OpaqueTy::CWideString
                            | OpaqueTy::CVoid
                            | OpaqueTy::ScopeArena { .. }
                            | OpaqueTy::Pool { .. }
                            | OpaqueTy::PoolKey { .. }
                            | OpaqueTy::AsyncTaskScope { .. }
                            | OpaqueTy::AsyncTask { .. }
                            | OpaqueTy::AsyncTaskGroup
                            | OpaqueTy::AsyncTaskReservation { .. }
                            | OpaqueTy::SerialExec => false,
                        },
                        TyKind::Adt { adt, args } if tys.is_option_adt(*adt) => tys
                            .get_args(*args)
                            .and_then(|ga| ga.tys.first().copied())
                            .is_some_and(|inner| matches!(tys.kind(inner), TyKind::RawPtr { .. })),
                        TyKind::Unit
                        | TyKind::Bool
                        | TyKind::Never
                        | TyKind::Adt { .. }
                        | TyKind::Tuple(_)
                        | TyKind::Array { .. }
                        | TyKind::Slice(_)
                        | TyKind::Ref { .. }
                        | TyKind::ScopePtr { .. }
                        | TyKind::ErrorUnion { .. }
                        | TyKind::FnPtr { .. }
                        | TyKind::Closure { .. }
                        | TyKind::Dyn { .. }
                        | TyKind::BoxDyn { .. }
                        | TyKind::Param(_) => false,
                    }
                };
                for &p in params {
                    if !is_c_abi_ir(p) {
                        return Err(fail(
                            fid,
                            "indirect `extern \"C\"` call parameter type is outside the C value ABI",
                        ));
                    }
                }
                if !matches!(tys.kind(*result), zil_ir::body::TyKind::Unit) && !is_c_abi_ir(*result)
                {
                    return Err(fail(
                        fid,
                        "indirect `extern \"C\"` call return type is outside the C value ABI",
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

/// Forged-IR soundness check: every `Rvalue::Reserve` must write to a local that is
/// strictly a ghost reservation anchor (`zil_semantics::ReceiverUses`),
/// never dereferenced, escaped, or passed to any call/return/aggregate.
pub(crate) fn check_ghost_reserve_anchors(module: &Module) -> Result<(), CheckError> {
    use zil_ir::body::{InstructionKind, Rvalue};
    for (fi, func) in module.functions.iter().enumerate() {
        let fid = FnId::from_index(fi);
        let body = &func.body;
        let mut uses = None;
        for block in &body.blocks {
            for inst in &block.instructions {
                if let InstructionKind::Assign {
                    dest,
                    value: Rvalue::Reserve { .. },
                } = &inst.kind
                {
                    let valid = dest.as_local().is_some_and(|pin| {
                        uses.get_or_insert_with(|| zil_semantics::ReceiverUses::new(body))
                            .is_ghost(pin)
                    });
                    if !valid {
                        return Err(CheckError {
                            function: fid,
                            kind: CheckErrorKind::DropBinding(
                                "Rvalue::Reserve destination must be a non-escaping ghost reservation anchor",
                            ),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}
