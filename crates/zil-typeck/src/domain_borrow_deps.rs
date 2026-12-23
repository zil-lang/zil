//! THIR-backed liveness, provenance, and interprocedural `domain_borrow_deps`
//! analysis for `EffectiveFnSig` (`spec/semantic-kernel.md §10.6`,
//! `spec/async.md §13.3`).
//!
//! Replaces heuristic AST scanning with:
//! 1. Resolved THIR calls (so `x |> f`, direct calls, method calls, closures,
//!    trait calls, and dynamic calls are analyzed uniformly).
//! 2. Exact suspend queries via `ModuleSuspendSummary` + THIR `FnRef`/closure/
//!    `DynCall`/`TraitCall`/`IntrinsicOp` resolution (never guessing by name).
//! 3. Lightweight mini-CFG construction per `ThirFn` and `ThirClosure` with
//!    exact backward liveness across suspension points (`if`/`match`/`while`/
//!    `loop`/`for`/short-circuit/early-return/temporaries).
//! 4. Monotone interprocedural fixed-point propagation over resolved calls,
//!    closures, and `go` tasks.

use std::collections::{BTreeSet, HashMap};

use zil_ir::body::{ClosureKind, IntrinsicOp};
use zil_syntax::ast;

use crate::effective_sig::{EffectiveDomainBorrowDep, EffectiveSuspendCondition};
use crate::infer::finalize::{dyn_call_is_sync_only, resolve_closure_for_suspend};
use crate::items::{FnDecl, Items};
use crate::suspend_summary::ModuleSuspendSummary;
use crate::thir::{Expr, ExprKind, FnRef, Pat, PatKind, ScopeTarget, Stmt, ThirFn};
use crate::ty::{OpaqueKind, Ty, TyData, Types};

/// Unbounded dynamic bitset for fast liveness computation over arbitrary slot counts.
#[derive(Clone, Default, PartialEq, Eq)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn insert(&mut self, bit: usize) -> bool {
        let w = bit / 64;
        let mask = 1u64 << (bit % 64);
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        let changed = (self.words[w] & mask) == 0;
        self.words[w] |= mask;
        changed
    }

    fn remove(&mut self, bit: usize) {
        let w = bit / 64;
        if w < self.words.len() {
            self.words[w] &= !(1u64 << (bit % 64));
        }
    }

    fn union_with(&mut self, other: &Self) -> bool {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        let mut changed = false;
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            let before = *dst;
            *dst |= src;
            if *dst != before {
                changed = true;
            }
        }
        changed
    }

    fn to_vec_excluding(&self, exclude: Option<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        for (wi, &word) in self.words.iter().enumerate() {
            let mut rem = word;
            while rem != 0 {
                let tz = rem.trailing_zeros() as usize;
                let idx = wi * 64 + tz;
                if exclude != Some(idx) {
                    out.push(idx);
                }
                rem &= rem - 1;
            }
        }
        out
    }
}

#[derive(Default, Clone)]
pub(crate) struct ParamDomainProfile {
    pub(crate) scope_ptr_regions: BTreeSet<u32>,
    pub(crate) direct_borrow_regions: BTreeSet<u32>,
    pub(crate) type_params: BTreeSet<usize>,
    pub(crate) has_ref: bool,
    pub(crate) has_container: bool,
    pub(crate) has_closure: bool,
    pub(crate) has_dyn: bool,
}

impl ParamDomainProfile {
    pub(crate) fn may_carry_borrow(&self) -> bool {
        self.has_ref
            || !self.type_params.is_empty()
            || self.has_container
            || self.has_closure
            || self.has_dyn
    }

    fn merge_from(&mut self, other: &Self) {
        self.scope_ptr_regions
            .extend(other.scope_ptr_regions.iter().copied());
        self.direct_borrow_regions
            .extend(other.direct_borrow_regions.iter().copied());
        self.type_params.extend(other.type_params.iter().copied());
        self.has_ref |= other.has_ref;
        self.has_container |= other.has_container;
        self.has_closure |= other.has_closure;
        self.has_dyn |= other.has_dyn;
    }
}

fn map_region(r: Option<u32>, reg_subst: Option<&[Option<u32>]>) -> Option<u32> {
    let idx = r?;
    match reg_subst {
        Some(rs) => rs.get(idx as usize).copied().flatten(),
        None => Some(idx),
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_param_domain_profile(
    ty: Ty,
    fdecl: &FnDecl<'_>,
    items: &Items<'_>,
    types: &Types,
    ty_subst: Option<&[Ty]>,
    reg_subst: Option<&[Option<u32>]>,
    out: &mut ParamDomainProfile,
    seen: &mut Vec<Ty>,
) {
    let ty = types.shallow(ty);
    if let TyData::Param(tp) = *types.data(ty)
        && let Some(subst) = ty_subst
    {
        if let Some(&mapped) = subst.get(tp as usize) {
            collect_param_domain_profile(mapped, fdecl, items, types, None, None, out, seen);
        }
        return;
    }
    if seen.contains(&ty) {
        return;
    }
    seen.push(ty);
    match types.data(ty) {
        TyData::Ref {
            region, pointee, ..
        } => {
            out.has_ref = true;
            if let Some(r) = map_region(*region, reg_subst) {
                out.direct_borrow_regions.insert(r);
            }
            collect_param_domain_profile(
                *pointee, fdecl, items, types, ty_subst, reg_subst, out, seen,
            );
        }
        TyData::ScopePtr { scope, pointee, .. } => {
            if let Some(r) = map_region(*scope, reg_subst) {
                out.scope_ptr_regions.insert(r);
            }
            let _ = pointee;
        }
        TyData::Param(tp) => {
            let idx = *tp as usize;
            out.type_params.insert(idx);
            if fdecl
                .generics
                .get(idx)
                .is_some_and(|g| g.callable.is_some())
            {
                out.has_closure = true;
            }
        }
        TyData::Opaque(op) => match op {
            OpaqueKind::Vec(inner)
            | OpaqueKind::VecIntoIter(inner)
            | OpaqueKind::Pool(inner)
            | OpaqueKind::Cell(inner)
            | OpaqueKind::Mutex(inner)
            | OpaqueKind::MutexGuard(inner)
            | OpaqueKind::AsyncTask { result: inner, .. }
            | OpaqueKind::AsyncTaskReservation { result: inner, .. } => {
                let mut inner_prof = ParamDomainProfile::default();
                collect_param_domain_profile(
                    *inner,
                    fdecl,
                    items,
                    types,
                    ty_subst,
                    reg_subst,
                    &mut inner_prof,
                    seen,
                );
                if inner_prof.may_carry_borrow() {
                    out.has_container = true;
                }
                out.merge_from(&inner_prof);
            }
            OpaqueKind::PoolKey(scope) => {
                if let Some(r) = map_region(*scope, reg_subst) {
                    out.scope_ptr_regions.insert(r);
                }
            }
            OpaqueKind::ScopeArena(crate::ty::ScopeAddrSpec::Param(r)) => {
                if let Some(mapped) = map_region(Some(*r), reg_subst) {
                    out.scope_ptr_regions.insert(mapped);
                }
            }
            OpaqueKind::ScopeArena(
                crate::ty::ScopeAddrSpec::Concrete(_) | crate::ty::ScopeAddrSpec::Var(_),
            ) => {}
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::ForeignCallback { .. }
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup => {}
        },
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element) => {
            let mut inner_prof = ParamDomainProfile::default();
            collect_param_domain_profile(
                *element,
                fdecl,
                items,
                types,
                ty_subst,
                reg_subst,
                &mut inner_prof,
                seen,
            );
            if inner_prof.may_carry_borrow() {
                out.has_container = true;
            }
            out.merge_from(&inner_prof);
        }
        TyData::Tuple(elems) | TyData::Union(elems) => {
            for &e in elems {
                collect_param_domain_profile(
                    e, fdecl, items, types, ty_subst, reg_subst, out, seen,
                );
            }
        }
        TyData::ErrorUnion { ok, err } => {
            collect_param_domain_profile(*ok, fdecl, items, types, ty_subst, reg_subst, out, seen);
            collect_param_domain_profile(*err, fdecl, items, types, ty_subst, reg_subst, out, seen);
        }
        TyData::Adt {
            adt, args, regions, ..
        } => {
            let mapped_regions: Vec<Option<u32>> =
                regions.iter().map(|r| map_region(*r, reg_subst)).collect();
            for r in mapped_regions.iter().flatten() {
                out.scope_ptr_regions.insert(*r);
            }
            let mapped_args: Vec<Ty> = args
                .iter()
                .map(|&a| {
                    let s = types.shallow(a);
                    if let TyData::Param(tp) = *types.data(s)
                        && let Some(ts) = ty_subst
                    {
                        ts.get(tp as usize).copied().unwrap_or(s)
                    } else {
                        s
                    }
                })
                .collect();
            for &a in &mapped_args {
                collect_param_domain_profile(a, fdecl, items, types, None, None, out, seen);
            }
            let def = items.adt(*adt);
            for v in &def.variants {
                for f in &v.fields {
                    collect_param_domain_profile(
                        f.ty,
                        fdecl,
                        items,
                        types,
                        Some(&mapped_args),
                        Some(&mapped_regions),
                        out,
                        seen,
                    );
                }
            }
        }
        TyData::Closure { .. } | TyData::ImplCallable { .. } => {
            out.has_closure = true;
        }
        TyData::DynCallable { .. } => {
            out.has_closure = true;
            out.has_dyn = true;
        }
        TyData::Dyn { .. } | TyData::BoxDyn { .. } => {
            out.has_dyn = true;
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::RawPtr { .. }
        | TyData::FnPtr { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => {}
    }
    seen.pop();
}

fn thir_ty_may_carry_ref(ty: Ty, items: &Items<'_>, types: &Types) -> bool {
    let mut seen = Vec::new();
    thir_ty_may_carry_ref_in(ty, items, types, None, &mut seen)
}

fn thir_ty_may_carry_ref_in(
    ty: Ty,
    items: &Items<'_>,
    types: &Types,
    ty_subst: Option<&[Ty]>,
    seen: &mut Vec<Ty>,
) -> bool {
    let ty = types.shallow(ty);
    if let TyData::Param(tp) = *types.data(ty)
        && let Some(subst) = ty_subst
    {
        return subst
            .get(tp as usize)
            .is_some_and(|&m| thir_ty_may_carry_ref_in(m, items, types, None, seen));
    }
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let res = match types.data(ty) {
        TyData::Ref { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. } => true,
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::RawPtr { .. }
        | TyData::FnPtr { .. }
        | TyData::ScopePtr { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
        TyData::Tuple(elems) | TyData::Union(elems) => elems
            .iter()
            .any(|&e| thir_ty_may_carry_ref_in(e, items, types, ty_subst, seen)),
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element) => {
            thir_ty_may_carry_ref_in(*element, items, types, ty_subst, seen)
        }
        TyData::ErrorUnion { ok, err } => {
            thir_ty_may_carry_ref_in(*ok, items, types, ty_subst, seen)
                || thir_ty_may_carry_ref_in(*err, items, types, ty_subst, seen)
        }
        TyData::Adt { adt, args, .. } => {
            let mapped_args: Vec<Ty> = args
                .iter()
                .map(|&a| {
                    let s = types.shallow(a);
                    if let TyData::Param(tp) = *types.data(s)
                        && let Some(ts) = ty_subst
                    {
                        ts.get(tp as usize).copied().unwrap_or(s)
                    } else {
                        s
                    }
                })
                .collect();
            let def = items.adt(*adt);
            def.variants.iter().any(|v| {
                v.fields
                    .iter()
                    .any(|f| thir_ty_may_carry_ref_in(f.ty, items, types, Some(&mapped_args), seen))
            })
        }
        TyData::Opaque(op) => match op {
            OpaqueKind::Vec(inner)
            | OpaqueKind::VecIntoIter(inner)
            | OpaqueKind::Pool(inner)
            | OpaqueKind::Cell(inner)
            | OpaqueKind::Mutex(inner)
            | OpaqueKind::MutexGuard(inner)
            | OpaqueKind::AsyncTask { result: inner, .. }
            | OpaqueKind::AsyncTaskReservation { result: inner, .. } => {
                thir_ty_may_carry_ref_in(*inner, items, types, ty_subst, seen)
            }
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::ForeignCallback { .. }
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::PoolKey(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup => false,
        },
    };
    seen.pop();
    res
}

fn thir_ty_may_carry_scope_ptr(ty: Ty, items: &Items<'_>, types: &Types) -> bool {
    let mut seen = Vec::new();
    thir_ty_may_carry_scope_ptr_in(ty, items, types, None, &mut seen)
}

fn thir_ty_may_carry_scope_ptr_in(
    ty: Ty,
    items: &Items<'_>,
    types: &Types,
    ty_subst: Option<&[Ty]>,
    seen: &mut Vec<Ty>,
) -> bool {
    let ty = types.shallow(ty);
    if let TyData::Param(tp) = *types.data(ty)
        && let Some(subst) = ty_subst
    {
        return subst
            .get(tp as usize)
            .is_some_and(|&m| thir_ty_may_carry_scope_ptr_in(m, items, types, None, seen));
    }
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let res = match types.data(ty) {
        TyData::ScopePtr { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. } => true,
        TyData::Ref { pointee, .. } => {
            thir_ty_may_carry_scope_ptr_in(*pointee, items, types, ty_subst, seen)
        }
        TyData::Opaque(op) => match op {
            OpaqueKind::ScopeArena(_) | OpaqueKind::PoolKey(_) => true,
            OpaqueKind::Vec(inner)
            | OpaqueKind::VecIntoIter(inner)
            | OpaqueKind::Pool(inner)
            | OpaqueKind::Cell(inner)
            | OpaqueKind::Mutex(inner)
            | OpaqueKind::MutexGuard(inner)
            | OpaqueKind::AsyncTask { result: inner, .. }
            | OpaqueKind::AsyncTaskReservation { result: inner, .. } => {
                thir_ty_may_carry_scope_ptr_in(*inner, items, types, ty_subst, seen)
            }
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::ForeignCallback { .. }
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup => false,
        },
        TyData::Tuple(elems) | TyData::Union(elems) => elems
            .iter()
            .any(|&e| thir_ty_may_carry_scope_ptr_in(e, items, types, ty_subst, seen)),
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element) => {
            thir_ty_may_carry_scope_ptr_in(*element, items, types, ty_subst, seen)
        }
        TyData::ErrorUnion { ok, err } => {
            thir_ty_may_carry_scope_ptr_in(*ok, items, types, ty_subst, seen)
                || thir_ty_may_carry_scope_ptr_in(*err, items, types, ty_subst, seen)
        }
        TyData::Adt {
            adt, args, regions, ..
        } => {
            let def = items.adt(*adt);
            if def.scope_addr.is_some() || !regions.is_empty() {
                true
            } else {
                let mapped_args: Vec<Ty> = args
                    .iter()
                    .map(|&a| {
                        let s = types.shallow(a);
                        if let TyData::Param(tp) = *types.data(s)
                            && let Some(ts) = ty_subst
                        {
                            ts.get(tp as usize).copied().unwrap_or(s)
                        } else {
                            s
                        }
                    })
                    .collect();
                def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        thir_ty_may_carry_scope_ptr_in(f.ty, items, types, Some(&mapped_args), seen)
                    })
                })
            }
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::RawPtr { .. }
        | TyData::FnPtr { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    };
    seen.pop();
    res
}

fn thir_ty_is_scope_owner(ty: Ty, items: &Items<'_>, types: &Types) -> bool {
    match types.data(types.shallow(ty)) {
        TyData::Opaque(OpaqueKind::ScopeArena(_)) => true,
        TyData::Adt { adt, .. } => items.adt(*adt).scope_addr.is_some(),
        TyData::Ref { pointee, .. } => match types.data(types.shallow(*pointee)) {
            TyData::Opaque(OpaqueKind::ScopeArena(_)) => true,
            TyData::Adt { adt, .. } => items.adt(*adt).scope_addr.is_some(),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Tuple(_)
            | TyData::Union(_)
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => false,
        },
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Tuple(_)
        | TyData::Union(_)
        | TyData::Array { .. }
        | TyData::ArrayConst { .. }
        | TyData::Slice(_)
        | TyData::ScopePtr { .. }
        | TyData::RawPtr { .. }
        | TyData::Opaque(_)
        | TyData::ErrorUnion { .. }
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

fn thir_ty_is_arena_ref(ty: Ty, types: &Types) -> bool {
    matches!(
        types.data(types.shallow(ty)),
        TyData::Ref { pointee, .. }
            if matches!(
                types.data(types.shallow(*pointee)),
                TyData::Opaque(OpaqueKind::ScopeArena(_))
            )
    )
}

fn thir_ty_is_shared_dyn_fn_ref(ty: Ty, types: &Types) -> bool {
    matches!(
        types.data(types.shallow(ty)),
        TyData::Ref {
            mutable: false,
            pointee,
            ..
        } if matches!(
            types.data(types.shallow(*pointee)),
            TyData::DynCallable {
                kind: ClosureKind::Fn,
                ..
            }
        )
    )
}

fn is_writable_ref_arg_ty(ty: Ty, items: &Items<'_>, types: &Types) -> Option<(bool, bool)> {
    let TyData::Ref {
        mutable, pointee, ..
    } = *types.data(types.shallow(ty))
    else {
        return None;
    };
    if thir_ty_is_arena_ref(ty, types) || thir_ty_is_scope_owner(pointee, items, types) {
        return None;
    }
    let writable = mutable
        || matches!(
            types.data(types.shallow(pointee)),
            TyData::Opaque(OpaqueKind::Cell(_) | OpaqueKind::Mutex(_))
        );
    if !writable {
        return None;
    }
    let dst_ptr = thir_ty_may_carry_scope_ptr(pointee, items, types);
    let dst_ref = thir_ty_may_carry_ref(pointee, items, types);
    if dst_ptr || dst_ref {
        Some((dst_ptr, dst_ref))
    } else {
        None
    }
}

fn is_suspend_intrinsic(op: IntrinsicOp) -> bool {
    matches!(
        op,
        IntrinsicOp::YieldNow
            | IntrinsicOp::AsyncBlocking
            | IntrinsicOp::AsyncSleepUntil
            | IntrinsicOp::AsyncWaitI32
            | IntrinsicOp::AsyncWaitI64
            | IntrinsicOp::AsyncWaitTaskScope
            | IntrinsicOp::AsyncIoWait
            | IntrinsicOp::TryJoin
            | IntrinsicOp::SelectRace
            | IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
    )
}

#[allow(clippy::too_many_arguments)]
fn call_may_suspend(
    callee: FnRef,
    type_args: &[Ty],
    args: &[Expr],
    items: &Items<'_>,
    types: &Types,
    summaries: &[ModuleSuspendSummary],
    fn_uncond_susp: &[bool],
    cl_may_susp: &[Vec<bool>],
) -> bool {
    if fn_uncond_susp
        .get(callee.0 as usize)
        .copied()
        .unwrap_or(false)
    {
        return true;
    }
    let cdecl = items.func(callee);
    let csumm = &summaries[cdecl.module.0 as usize];

    for &pidx in csumm.invoked_params(cdecl.ast) {
        let Some(arg) = args.get(pidx) else {
            return true;
        };
        if let Some((owner, cid)) = resolve_closure_for_suspend(types, arg.ty) {
            if cl_may_susp
                .get(owner)
                .and_then(|v| v.get(cid))
                .copied()
                .unwrap_or(true)
            {
                return true;
            }
        } else {
            let mut aty = types.shallow(arg.ty);
            while let TyData::Ref { pointee, .. } = *types.data(aty) {
                aty = types.shallow(pointee);
            }
            if !matches!(types.data(aty), TyData::FnPtr { .. }) {
                return true;
            }
        }
    }

    for (pidx, method) in csumm.invoked_param_methods(cdecl.ast) {
        let Some(param) = cdecl.params.get(*pidx) else {
            continue;
        };
        let mut pty = types.shallow(param.ty);
        while let TyData::Ref { pointee, .. } = *types.data(pty) {
            pty = types.shallow(pointee);
        }
        let TyData::Param(tp) = *types.data(pty) else {
            continue;
        };
        let Some(gen_info) = cdecl.generics.get(tp as usize) else {
            continue;
        };
        let mut any_non_sync_bound = false;
        let mut matching_traits = Vec::new();
        for b in &gen_info.traits {
            let tr = items.trait_decl(b.trait_ref);
            if let Some(m) = tr.methods.iter().find(|m| m.name == *method) {
                matching_traits.push(b.trait_ref);
                if !m.sync_only {
                    any_non_sync_bound = true;
                }
            }
        }
        if !any_non_sync_bound && method == "close" {
            let is_iter = gen_info.traits.iter().any(|b| {
                matches!(
                    items.trait_decl(b.trait_ref).name.as_str(),
                    "std.iter.Iterator"
                        | "Iterator"
                        | "std.iter.LendingIterator"
                        | "LendingIterator"
                )
            });
            if is_iter {
                any_non_sync_bound = true;
            }
        }
        if !any_non_sync_bound {
            continue;
        }
        let concrete_arg = type_args.get(tp as usize).map(|&t| types.shallow(t));
        match concrete_arg.map(|t| types.data(t)) {
            Some(
                TyData::Param(_)
                | TyData::Dyn { .. }
                | TyData::BoxDyn { .. }
                | TyData::DynCallable { .. }
                | TyData::ImplCallable { .. }
                | TyData::OpaqueReturn { .. }
                | TyData::Var(_)
                | TyData::Assoc { .. }
                | TyData::SelfParam,
            )
            | None => return true,
            Some(_) => {
                let target_ty = concrete_arg.unwrap();
                let impl_susp = items.trait_impls.iter().any(|imp| {
                    (matching_traits.is_empty() || matching_traits.contains(&imp.trait_ref))
                        && impl_matches_concrete_ty(imp.target, target_ty, types)
                        && imp.methods.iter().any(|(mname, fn_ref)| {
                            mname == method
                                && fn_uncond_susp
                                    .get(fn_ref.0 as usize)
                                    .copied()
                                    .unwrap_or(false)
                        })
                });
                if impl_susp {
                    return true;
                }
            }
        }
    }

    false
}

fn impl_matches_concrete_ty(impl_target: Ty, concrete: Ty, types: &Types) -> bool {
    match (
        types.data(types.shallow(impl_target)),
        types.data(types.shallow(concrete)),
    ) {
        (TyData::Adt { adt: a, .. }, TyData::Adt { adt: b, .. }) => a == b,
        (TyData::Param(_), _) => true,
        (a, b) => a == b,
    }
}

fn trait_call_may_suspend(
    trait_ref: crate::ty::TraitRef,
    self_ty: Ty,
    method: &str,
    items: &Items<'_>,
    types: &Types,
    fn_uncond_susp: &[bool],
) -> bool {
    let tr = items.trait_decl(trait_ref);
    if tr.methods.iter().any(|m| m.name == method && m.sync_only) {
        return false;
    }
    let sty = types.shallow(self_ty);
    if matches!(
        types.data(sty),
        TyData::Param(_)
            | TyData::Dyn { .. }
            | TyData::BoxDyn { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::ImplCallable { .. }
            | TyData::Assoc { .. }
            | TyData::SelfParam
            | TyData::Var(_)
    ) {
        return true;
    }
    items.trait_impls.iter().any(|imp| {
        imp.trait_ref == trait_ref
            && impl_matches_concrete_ty(imp.target, sty, types)
            && imp.methods.iter().any(|(mname, fn_ref)| {
                mname == method
                    && fn_uncond_susp
                        .get(fn_ref.0 as usize)
                        .copied()
                        .unwrap_or(false)
            })
    })
}

fn closure_call_may_suspend(closure_ty: Ty, types: &Types, cl_may_susp: &[Vec<bool>]) -> bool {
    if let Some((owner, cid)) = resolve_closure_for_suspend(types, closure_ty) {
        return cl_may_susp
            .get(owner)
            .and_then(|v| v.get(cid))
            .copied()
            .unwrap_or(true);
    }
    let mut cur = types.shallow(closure_ty);
    while let TyData::Ref { pointee, .. } = *types.data(cur) {
        cur = types.shallow(pointee);
    }
    !matches!(types.data(cur), TyData::FnPtr { .. })
}

type MiniSlot = usize;

#[derive(Clone)]
enum MiniRhs {
    Clear,
    CopyOrigin {
        src: MiniSlot,
        from_deref: bool,
        carry_ptr: bool,
        carry_borrow: bool,
    },
    BorrowPlace {
        base: MiniSlot,
        base_has_deref: bool,
        derefs_scope_ptr: bool,
        base_is_scope_owner: bool,
        is_arena_ref: bool,
        is_shared_dyn_fn: bool,
        carry_ptr: bool,
    },
    ScopePlace {
        value: MiniSlot,
        arena_region: Option<u32>,
        owner_slot: Option<MiniSlot>,
        carry_borrow: bool,
    },
    Aggregate {
        srcs: Vec<MiniSlot>,
        closure_id: Option<(usize, usize)>,
        carry_ptr: bool,
        carry_borrow: bool,
    },
    ContainerRead {
        container: MiniSlot,
        carry_ptr: bool,
        carry_borrow: bool,
        is_ref: bool,
    },
}

impl MiniRhs {
    fn for_each_use(&self, mut f: impl FnMut(MiniSlot)) {
        match self {
            MiniRhs::Clear => {}
            MiniRhs::CopyOrigin { src, .. } => f(*src),
            MiniRhs::BorrowPlace { base, .. } => f(*base),
            MiniRhs::ScopePlace {
                value, owner_slot, ..
            } => {
                f(*value);
                if let Some(os) = owner_slot {
                    f(*os);
                }
            }
            MiniRhs::Aggregate { srcs, .. } => {
                for &s in srcs {
                    f(s);
                }
            }
            MiniRhs::ContainerRead { container, .. } => f(*container),
        }
    }
}

#[derive(Clone)]
enum MiniCallKind {
    Direct {
        callee: FnRef,
        invoked_closure_args: Vec<(usize, usize)>,
    },
    Closure {
        owner: usize,
        id: usize,
        closure_slot: MiniSlot,
    },
    UnknownCallable {
        closure_slot: Option<MiniSlot>,
    },
    SuspendOp,
    GoSpawn {
        owner: usize,
        id: usize,
        capture_slots: Vec<MiniSlot>,
    },
}

#[derive(Clone)]
enum MiniOp {
    Assign {
        dst: MiniSlot,
        rhs: MiniRhs,
        strong: bool,
    },
    DerefWrite {
        ptr: MiniSlot,
        value: MiniSlot,
    },
    ContainerMutate {
        container: MiniSlot,
        value: MiniSlot,
    },
    Swap {
        left: MiniSlot,
        left_deref: bool,
        right: MiniSlot,
        right_deref: bool,
    },
    Use(MiniSlot),
    Call {
        kind: MiniCallKind,
        args: Vec<MiniSlot>,
        writable_args: Vec<(MiniSlot, bool, bool)>,
        dst: MiniSlot,
        dst_carry_ptr: bool,
        dst_carry_borrow: bool,
        may_suspend: bool,
    },
    Return(MiniSlot),
}

impl MiniOp {
    fn strong_def(&self) -> Option<MiniSlot> {
        match self {
            MiniOp::Assign {
                dst, strong: true, ..
            } => Some(*dst),
            MiniOp::Call { dst, .. } => Some(*dst),
            MiniOp::Assign { strong: false, .. }
            | MiniOp::DerefWrite { .. }
            | MiniOp::ContainerMutate { .. }
            | MiniOp::Swap { .. }
            | MiniOp::Use(_)
            | MiniOp::Return(_) => None,
        }
    }

    fn for_each_use(&self, mut f: impl FnMut(MiniSlot)) {
        match self {
            MiniOp::Assign { dst, rhs, strong } => {
                if !*strong {
                    f(*dst);
                }
                rhs.for_each_use(f);
            }
            MiniOp::DerefWrite { ptr, value } => {
                f(*ptr);
                f(*value);
            }
            MiniOp::ContainerMutate { container, value } => {
                f(*container);
                f(*value);
            }
            MiniOp::Swap { left, right, .. } => {
                f(*left);
                f(*right);
            }
            MiniOp::Use(s) | MiniOp::Return(s) => f(*s),
            MiniOp::Call { kind, args, .. } => {
                for &a in args {
                    f(a);
                }
                match kind {
                    MiniCallKind::Closure { closure_slot, .. } => f(*closure_slot),
                    MiniCallKind::UnknownCallable {
                        closure_slot: Some(cs),
                    } => f(*cs),
                    MiniCallKind::GoSpawn { capture_slots, .. } => {
                        for &c in capture_slots {
                            f(c);
                        }
                    }
                    MiniCallKind::Direct { .. }
                    | MiniCallKind::UnknownCallable { closure_slot: None }
                    | MiniCallKind::SuspendOp => {}
                }
            }
        }
    }
}

#[derive(Default)]
struct MiniBlock {
    ops: Vec<MiniOp>,
    succs: Vec<usize>,
}

struct MiniCfg {
    num_slots: usize,
    blocks: Vec<MiniBlock>,
    /// Precomputed slots live *during* each suspending `MiniOp::Call` (at `(block_idx, op_idx)`),
    /// excluding `call.dst`.
    call_live_during: HashMap<(usize, usize), Vec<MiniSlot>>,
}

impl MiniCfg {
    fn compute_liveness(&mut self) {
        let n = self.blocks.len();
        let mut live_in: Vec<BitSet> = vec![BitSet::default(); n];
        let mut live_out: Vec<BitSet> = vec![BitSet::default(); n];

        let mut changed = true;
        while changed {
            changed = false;
            for bi in (0..n).rev() {
                let mut out = BitSet::default();
                for &succ in &self.blocks[bi].succs {
                    if succ < n {
                        out.union_with(&live_in[succ]);
                    }
                }
                let mut cur = out.clone();
                for op in self.blocks[bi].ops.iter().rev() {
                    if let Some(d) = op.strong_def() {
                        cur.remove(d);
                    }
                    op.for_each_use(|u| {
                        cur.insert(u);
                    });
                }
                if live_out[bi] != out {
                    live_out[bi] = out;
                }
                if live_in[bi] != cur {
                    live_in[bi] = cur;
                    changed = true;
                }
            }
        }

        self.call_live_during.clear();
        for bi in 0..n {
            let mut cur = live_out[bi].clone();
            for (oi, op) in self.blocks[bi].ops.iter().enumerate().rev() {
                if let MiniOp::Call {
                    dst,
                    may_suspend: true,
                    ..
                } = op
                {
                    let during = cur.to_vec_excluding(Some(*dst));
                    if !during.is_empty() {
                        self.call_live_during.insert((bi, oi), during);
                    }
                }
                if let Some(d) = op.strong_def() {
                    cur.remove(d);
                }
                op.for_each_use(|u| {
                    cur.insert(u);
                });
            }
        }
    }
}

struct PlaceInfo {
    root: MiniSlot,
    has_deref: bool,
    derefs_scope_ptr: bool,
    root_is_scope_owner: bool,
    is_direct_local: bool,
}

#[derive(Clone)]
enum MiniCleanup<'a> {
    Defer(&'a Expr),
    ForClose {
        iter_local: MiniSlot,
        iter_ty: Ty,
        close_fn: Option<FnRef>,
    },
}

#[derive(Clone, Default)]
struct MiniScopeFrame<'a> {
    has_task_scope: bool,
    cleanups: Vec<MiniCleanup<'a>>,
}

#[derive(Clone, Copy)]
struct MiniLoopFrame {
    continue_bb: usize,
    break_bb: usize,
    frame_depth: usize,
}

struct MiniCfgBuilder<'a> {
    owner_fn: usize,
    items: &'a Items<'a>,
    types: &'a Types,
    summaries: &'a [ModuleSuspendSummary],
    fn_uncond_susp: &'a [bool],
    cl_may_susp: &'a [Vec<bool>],
    local_tys: &'a [Ty],
    capture_tys: &'a [Ty],
    next_slot: usize,
    blocks: Vec<MiniBlock>,
    cur_bb: Option<usize>,
    loop_stack: Vec<MiniLoopFrame>,
    frames: Vec<MiniScopeFrame<'a>>,
    in_defer_unwind: bool,
}

impl<'a> MiniCfgBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn build(
        owner_fn: usize,
        items: &'a Items<'a>,
        types: &'a Types,
        summaries: &'a [ModuleSuspendSummary],
        fn_uncond_susp: &'a [bool],
        cl_may_susp: &'a [Vec<bool>],
        local_tys: &'a [Ty],
        capture_tys: &'a [Ty],
        body: &'a Expr,
    ) -> MiniCfg {
        let mut b = MiniCfgBuilder {
            owner_fn,
            items,
            types,
            summaries,
            fn_uncond_susp,
            cl_may_susp,
            local_tys,
            capture_tys,
            next_slot: local_tys.len() + capture_tys.len(),
            blocks: vec![MiniBlock::default()],
            cur_bb: Some(0),
            loop_stack: Vec::new(),
            frames: Vec::new(),
            in_defer_unwind: false,
        };
        let tail = b.lower_expr(body);
        if b.cur_bb.is_some() {
            b.unwind_frames_to(0);
            if b.cur_bb.is_some() {
                b.emit(MiniOp::Return(tail));
                b.cur_bb = None;
            }
        }
        let mut cfg = MiniCfg {
            num_slots: b.next_slot,
            blocks: b.blocks,
            call_live_during: HashMap::new(),
        };
        cfg.compute_liveness();
        cfg
    }

    fn fresh_slot(&mut self) -> MiniSlot {
        let s = self.next_slot;
        self.next_slot += 1;
        s
    }

    fn new_block(&mut self) -> usize {
        let id = self.blocks.len();
        self.blocks.push(MiniBlock::default());
        id
    }

    fn emit(&mut self, op: MiniOp) {
        if let Some(bb) = self.cur_bb {
            self.blocks[bb].ops.push(op);
        }
    }

    fn link(&mut self, from: usize, to: usize) {
        if !self.blocks[from].succs.contains(&to) {
            self.blocks[from].succs.push(to);
        }
    }

    fn slot_ty(&self, slot: MiniSlot) -> Option<Ty> {
        if slot < self.local_tys.len() {
            Some(self.local_tys[slot])
        } else {
            self.capture_tys.get(slot - self.local_tys.len()).copied()
        }
    }

    fn emit_for_close_cleanup(
        &mut self,
        iter_local: MiniSlot,
        iter_ty: Ty,
        close_fn: Option<FnRef>,
    ) {
        let close_susp = match close_fn {
            Some(cf) => self
                .fn_uncond_susp
                .get(cf.0 as usize)
                .copied()
                .unwrap_or(false),
            None => {
                let ity = self.types.shallow(iter_ty);
                matches!(self.types.data(ity), TyData::Param(_))
            }
        };
        if close_susp {
            let dst = self.fresh_slot();
            let kind = match close_fn {
                Some(cf) => MiniCallKind::Direct {
                    callee: cf,
                    invoked_closure_args: Vec::new(),
                },
                None => MiniCallKind::SuspendOp,
            };
            self.emit(MiniOp::Call {
                kind,
                args: vec![iter_local],
                writable_args: Vec::new(),
                dst,
                dst_carry_ptr: false,
                dst_carry_borrow: false,
                may_suspend: true,
            });
        } else {
            self.emit(MiniOp::Use(iter_local));
        }
    }

    /// Unwinds active scope frames from innermost down to `start_depth` in the
    /// exact order used by IR lowering (`build/builder.rs::unwind_to_range`):
    /// for each frame from innermost to outermost, drain any active task scope
    /// first, then run registered cleanups (`defer`, `ForClose`) in LIFO order.
    fn unwind_frames_to(&mut self, start_depth: usize) {
        let start_depth = start_depth.min(self.frames.len());
        let frames_to_run: Vec<MiniScopeFrame<'a>> =
            self.frames[start_depth..].iter().rev().cloned().collect();
        for frame in frames_to_run {
            if self.cur_bb.is_none() {
                return;
            }
            if frame.has_task_scope {
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::SuspendOp,
                    args: Vec::new(),
                    writable_args: Vec::new(),
                    dst,
                    dst_carry_ptr: false,
                    dst_carry_borrow: false,
                    may_suspend: true,
                });
            }
            for cleanup in frame.cleanups.into_iter().rev() {
                if self.cur_bb.is_none() {
                    return;
                }
                match cleanup {
                    MiniCleanup::Defer(d) => {
                        if !self.in_defer_unwind {
                            self.in_defer_unwind = true;
                            let _ = self.lower_expr(d);
                            self.in_defer_unwind = false;
                        }
                    }
                    MiniCleanup::ForClose {
                        iter_local,
                        iter_ty,
                        close_fn,
                    } => {
                        self.emit_for_close_cleanup(iter_local, iter_ty, close_fn);
                    }
                }
            }
        }
    }

    fn lower_place(&mut self, expr: &'a Expr) -> PlaceInfo {
        match &expr.kind {
            ExprKind::Local(lid) => {
                let slot = lid.0 as usize;
                let owner = self
                    .slot_ty(slot)
                    .is_some_and(|t| thir_ty_is_scope_owner(t, self.items, self.types));
                PlaceInfo {
                    root: slot,
                    has_deref: false,
                    derefs_scope_ptr: false,
                    root_is_scope_owner: owner,
                    is_direct_local: true,
                }
            }
            ExprKind::Capture(ci) => {
                let slot = self.local_tys.len() + *ci as usize;
                let owner = self
                    .slot_ty(slot)
                    .is_some_and(|t| thir_ty_is_scope_owner(t, self.items, self.types));
                PlaceInfo {
                    root: slot,
                    has_deref: false,
                    derefs_scope_ptr: false,
                    root_is_scope_owner: owner,
                    is_direct_local: false,
                }
            }
            ExprKind::Field { base, .. } | ExprKind::TupleField { base, .. } => {
                let mut info = self.lower_place(base);
                info.is_direct_local = false;
                info
            }
            ExprKind::Index { base, index } => {
                let idx_slot = self.lower_expr(index);
                self.emit(MiniOp::Use(idx_slot));
                let mut info = self.lower_place(base);
                info.is_direct_local = false;
                info
            }
            ExprKind::Deref(inner) => {
                let mut info = self.lower_place(inner);
                info.has_deref = true;
                info.is_direct_local = false;
                info
            }
            ExprKind::ScopeDeref { ptr, .. } => {
                let ptr_slot = self.lower_expr(ptr);
                PlaceInfo {
                    root: ptr_slot,
                    has_deref: false,
                    derefs_scope_ptr: true,
                    root_is_scope_owner: false,
                    is_direct_local: false,
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
            | ExprKind::UnsizeDyn { .. }
            | ExprKind::PoolNew
            | ExprKind::PoolPut { .. }
            | ExprKind::PoolGet { .. }
            | ExprKind::PoolRemove { .. }
            | ExprKind::PoolLen { .. }
            | ExprKind::ScopeMerge { .. }
            | ExprKind::ForClose { .. }
            | ExprKind::CellNew { .. }
            | ExprKind::CellGet { .. }
            | ExprKind::CellSet { .. }
            | ExprKind::CellReplace { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::PtrAdd { .. }
            | ExprKind::UnsafeBlock(_)
            | ExprKind::SyncBlock(_)
            | ExprKind::SerialBlock { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::Select { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Call { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => {
                let s = self.lower_expr(expr);
                let owner = thir_ty_is_scope_owner(expr.ty, self.items, self.types);
                PlaceInfo {
                    root: s,
                    has_deref: false,
                    derefs_scope_ptr: false,
                    root_is_scope_owner: owner,
                    is_direct_local: false,
                }
            }
        }
    }

    fn bind_pat(
        &mut self,
        pat: &Pat,
        src: MiniSlot,
        has_deref: bool,
        derefs_scope_ptr: bool,
        root_is_scope_owner: bool,
    ) {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => {
                self.emit(MiniOp::Use(src));
            }
            PatKind::Binding(lid) => {
                let dst = lid.0 as usize;
                let dst_ty = self.slot_ty(dst).unwrap_or(pat.ty);
                let carry_ptr = thir_ty_may_carry_scope_ptr(dst_ty, self.items, self.types);
                let carry_borrow = thir_ty_may_carry_ref(dst_ty, self.items, self.types);
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::CopyOrigin {
                        src,
                        from_deref: has_deref,
                        carry_ptr,
                        carry_borrow,
                    },
                    strong: true,
                });
            }
            PatKind::RefBinding { local, .. } => {
                let dst = local.0 as usize;
                let dst_ty = self.slot_ty(dst).unwrap_or(pat.ty);
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::BorrowPlace {
                        base: src,
                        base_has_deref: has_deref,
                        derefs_scope_ptr,
                        base_is_scope_owner: root_is_scope_owner,
                        is_arena_ref: thir_ty_is_arena_ref(dst_ty, self.types),
                        is_shared_dyn_fn: thir_ty_is_shared_dyn_fn_ref(dst_ty, self.types),
                        carry_ptr: thir_ty_may_carry_scope_ptr(dst_ty, self.items, self.types),
                    },
                    strong: true,
                });
            }
            PatKind::Deref(inner) => {
                self.bind_pat(inner, src, true, derefs_scope_ptr, root_is_scope_owner);
            }
            PatKind::ErrorArm { inner, .. } | PatKind::UnionArm { inner, .. } => {
                self.bind_pat(inner, src, has_deref, derefs_scope_ptr, root_is_scope_owner);
            }
            PatKind::Tuple(ps) | PatKind::Adt { fields: ps, .. } => {
                if ps.is_empty() {
                    self.emit(MiniOp::Use(src));
                } else {
                    for p in ps {
                        self.bind_pat(p, src, has_deref, derefs_scope_ptr, root_is_scope_owner);
                    }
                }
            }
        }
    }

    fn lower_expr(&mut self, expr: &'a Expr) -> MiniSlot {
        let carry_ptr = thir_ty_may_carry_scope_ptr(expr.ty, self.items, self.types);
        let carry_borrow = thir_ty_may_carry_ref(expr.ty, self.items, self.types);

        match &expr.kind {
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew => {
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::TaskScopeNew => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.has_task_scope = true;
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Local(lid) => lid.0 as usize,
            ExprKind::Capture(ci) => self.local_tys.len() + *ci as usize,
            ExprKind::Field { base, .. } | ExprKind::TupleField { base, .. } => {
                let p = self.lower_place(base);
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::CopyOrigin {
                            src: p.root,
                            from_deref: p.has_deref,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                } else {
                    self.emit(MiniOp::Use(p.root));
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                }
                dst
            }
            ExprKind::Index { base, index } => {
                let bslot = self.lower_expr(base);
                let islot = self.lower_expr(index);
                self.emit(MiniOp::Use(islot));
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::ContainerRead {
                            container: bslot,
                            carry_ptr,
                            carry_borrow,
                            is_ref: false,
                        },
                        strong: true,
                    });
                } else {
                    self.emit(MiniOp::Use(bslot));
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                }
                dst
            }
            ExprKind::Deref(inner) => {
                let islot = self.lower_expr(inner);
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::CopyOrigin {
                            src: islot,
                            from_deref: true,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                } else {
                    self.emit(MiniOp::Use(islot));
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                }
                dst
            }
            ExprKind::ScopeDeref { ptr, .. } => {
                let pslot = self.lower_expr(ptr);
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::CopyOrigin {
                            src: pslot,
                            from_deref: false,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                } else {
                    self.emit(MiniOp::Use(pslot));
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                }
                dst
            }
            ExprKind::ScopePlace { target, value, .. }
            | ExprKind::ScopeTryPlace { target, value, .. } => {
                let vslot = self.lower_expr(value);
                let (arena_region, owner_slot) = match *target {
                    ScopeTarget::ParamArena(r) => (Some(r), None),
                    ScopeTarget::LocalArena(lid) | ScopeTarget::StructLocal { local: lid, .. } => {
                        (None, Some(lid.0 as usize))
                    }
                };
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ScopePlace {
                        value: vslot,
                        arena_region,
                        owner_slot,
                        carry_borrow,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::Borrow { place, .. } => {
                let p = self.lower_place(place);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::BorrowPlace {
                        base: p.root,
                        base_has_deref: p.has_deref,
                        derefs_scope_ptr: p.derefs_scope_ptr,
                        base_is_scope_owner: p.root_is_scope_owner,
                        is_arena_ref: thir_ty_is_arena_ref(expr.ty, self.types),
                        is_shared_dyn_fn: thir_ty_is_shared_dyn_fn_ref(expr.ty, self.types),
                        carry_ptr,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                let p = self.lower_place(place);
                if let Some(s) = start {
                    let ss = self.lower_expr(s);
                    self.emit(MiniOp::Use(ss));
                }
                if let Some(e) = end {
                    let es = self.lower_expr(e);
                    self.emit(MiniOp::Use(es));
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::BorrowPlace {
                        base: p.root,
                        base_has_deref: p.has_deref,
                        derefs_scope_ptr: p.derefs_scope_ptr,
                        base_is_scope_owner: p.root_is_scope_owner,
                        is_arena_ref: false,
                        is_shared_dyn_fn: false,
                        carry_ptr,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner } => {
                let islot = self.lower_expr(inner);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: islot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: false,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::PoolPut { pool, value } => {
                let pslot = self.lower_expr(pool);
                let vslot = self.lower_expr(value);
                self.emit(MiniOp::ContainerMutate {
                    container: pslot,
                    value: vslot,
                });
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::PoolGet { pool, key, .. } => {
                let pslot = self.lower_expr(pool);
                let kslot = self.lower_expr(key);
                self.emit(MiniOp::Use(kslot));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: pslot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: true,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::PoolRemove { pool, key } => {
                let pslot = self.lower_expr(pool);
                let kslot = self.lower_expr(key);
                self.emit(MiniOp::Use(kslot));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: pslot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: false,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::PoolLen { pool } => {
                let pslot = self.lower_expr(pool);
                self.emit(MiniOp::Use(pslot));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::CellNew { value } => {
                let vslot = self.lower_expr(value);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: vslot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: false,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::CellGet { cell } => {
                let cslot = self.lower_expr(cell);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: cslot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: false,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::CellSet { cell, value } => {
                let cslot = self.lower_expr(cell);
                let vslot = self.lower_expr(value);
                self.emit(MiniOp::ContainerMutate {
                    container: cslot,
                    value: vslot,
                });
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::CellReplace { cell, value } => {
                let cslot = self.lower_expr(cell);
                let vslot = self.lower_expr(value);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::ContainerRead {
                        container: cslot,
                        carry_ptr,
                        carry_borrow,
                        is_ref: false,
                    },
                    strong: true,
                });
                self.emit(MiniOp::ContainerMutate {
                    container: cslot,
                    value: vslot,
                });
                dst
            }
            ExprKind::AddrOf { place, .. } => {
                let p = self.lower_place(place);
                self.emit(MiniOp::Use(p.root));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::PtrCast { operand }
            | ExprKind::Len(operand)
            | ExprKind::Unary { operand, .. }
            | ExprKind::Convert { operand }
            | ExprKind::CtEval(operand) => {
                let s = self.lower_expr(operand);
                self.emit(MiniOp::Use(s));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::PtrAdd { ptr: a, count: b } | ExprKind::Binary { lhs: a, rhs: b, .. } => {
                let sa = self.lower_expr(a);
                let sb = self.lower_expr(b);
                self.emit(MiniOp::Use(sa));
                self.emit(MiniOp::Use(sb));
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Logical { lhs, rhs, .. } => {
                let sl = self.lower_expr(lhs);
                self.emit(MiniOp::Use(sl));
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let rhs_bb = self.new_block();
                let merge_bb = self.new_block();
                self.link(entry_bb, rhs_bb);
                self.link(entry_bb, merge_bb);
                self.cur_bb = Some(rhs_bb);
                let sr = self.lower_expr(rhs);
                self.emit(MiniOp::Use(sr));
                if let Some(end_rhs) = self.cur_bb {
                    self.link(end_rhs, merge_bb);
                }
                self.cur_bb = Some(merge_bb);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::ScopeMerge { body: inner, .. } => self.lower_expr(inner),
            ExprKind::ForClose {
                iter_local,
                iter_ty,
                close_fn,
                body,
                ..
            } => {
                let frame_depth = self.frames.len();
                self.frames.push(MiniScopeFrame {
                    has_task_scope: false,
                    cleanups: vec![MiniCleanup::ForClose {
                        iter_local: iter_local.0 as usize,
                        iter_ty: *iter_ty,
                        close_fn: *close_fn,
                    }],
                });
                let res = self.lower_expr(body);
                if self.cur_bb.is_some() {
                    self.unwind_frames_to(frame_depth);
                }
                self.frames.pop();
                res
            }
            ExprKind::Go {
                closure, captures, ..
            } => {
                let cap_slots: Vec<MiniSlot> =
                    captures.iter().map(|c| self.lower_expr(c)).collect();
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::GoSpawn {
                        owner: self.owner_fn,
                        id: closure.0 as usize,
                        capture_slots: cap_slots,
                    },
                    args: Vec::new(),
                    writable_args: Vec::new(),
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: false,
                });
                dst
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    let gs = self.lower_expr(g);
                    self.emit(MiniOp::Use(gs));
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::TaskReserveStart {
                reservation,
                closure,
                captures,
                ..
            } => {
                let rslot = self.lower_expr(reservation);
                self.emit(MiniOp::Use(rslot));
                let cap_slots: Vec<MiniSlot> =
                    captures.iter().map(|c| self.lower_expr(c)).collect();
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::GoSpawn {
                        owner: self.owner_fn,
                        id: closure.0 as usize,
                        capture_slots: cap_slots,
                    },
                    args: Vec::new(),
                    writable_args: Vec::new(),
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: false,
                });
                dst
            }
            ExprKind::TaskWait(t) | ExprKind::TaskCancel(t) => {
                let tslot = self.lower_expr(t);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::SuspendOp,
                    args: vec![tslot],
                    writable_args: Vec::new(),
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: true,
                });
                dst
            }
            ExprKind::Select { arms } => {
                let mut all_caps = Vec::new();
                for arm in arms {
                    let cslots: Vec<MiniSlot> =
                        arm.captures.iter().map(|c| self.lower_expr(c)).collect();
                    let dummy = self.fresh_slot();
                    self.emit(MiniOp::Call {
                        kind: MiniCallKind::GoSpawn {
                            owner: self.owner_fn,
                            id: arm.closure.0 as usize,
                            capture_slots: cslots.clone(),
                        },
                        args: Vec::new(),
                        writable_args: Vec::new(),
                        dst: dummy,
                        dst_carry_ptr: false,
                        dst_carry_borrow: false,
                        may_suspend: false,
                    });
                    all_caps.extend(cslots);
                }
                let cand_slot = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::SuspendOp,
                    args: all_caps,
                    writable_args: Vec::new(),
                    dst: cand_slot,
                    dst_carry_ptr: true,
                    dst_carry_borrow: true,
                    may_suspend: true,
                });
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let merge_bb = self.new_block();
                let res_slot = self.fresh_slot();
                let mut any_reachable = false;
                for arm in arms {
                    let arm_bb = self.new_block();
                    self.link(entry_bb, arm_bb);
                    self.cur_bb = Some(arm_bb);
                    self.bind_pat(&arm.pat, cand_slot, false, false, false);
                    let hslot = self.lower_expr(&arm.handler);
                    if let Some(end_arm) = self.cur_bb {
                        self.emit(MiniOp::Assign {
                            dst: res_slot,
                            rhs: MiniRhs::CopyOrigin {
                                src: hslot,
                                from_deref: false,
                                carry_ptr,
                                carry_borrow,
                            },
                            strong: true,
                        });
                        self.link(end_arm, merge_bb);
                        any_reachable = true;
                    }
                }
                self.cur_bb = if any_reachable { Some(merge_bb) } else { None };
                res_slot
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
                ..
            } => {
                let mut arg_slots = Vec::with_capacity(args.len());
                let mut writable_args = Vec::new();
                for a in args {
                    let s = self.lower_expr(a);
                    if let Some((dp, dr)) = is_writable_ref_arg_ty(a.ty, self.items, self.types) {
                        writable_args.push((s, dp, dr));
                    }
                    arg_slots.push(s);
                }
                let may_susp = call_may_suspend(
                    *callee,
                    type_args,
                    args,
                    self.items,
                    self.types,
                    self.summaries,
                    self.fn_uncond_susp,
                    self.cl_may_susp,
                );
                let cdecl = self.items.func(*callee);
                let csumm = &self.summaries[cdecl.module.0 as usize];
                let mut invoked_closure_args = Vec::new();
                for &pidx in csumm.invoked_params(cdecl.ast) {
                    if let Some(arg) = args.get(pidx)
                        && let Some((owner, cid)) = resolve_closure_for_suspend(self.types, arg.ty)
                    {
                        invoked_closure_args.push((owner, cid));
                    }
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::Direct {
                        callee: *callee,
                        invoked_closure_args,
                    },
                    args: arg_slots,
                    writable_args,
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: may_susp,
                });
                dst
            }
            ExprKind::ClosureCall { closure, args, .. } => {
                let cslot = self.lower_expr(closure);
                let mut arg_slots = Vec::with_capacity(args.len());
                let mut writable_args = Vec::new();
                for a in args {
                    let s = self.lower_expr(a);
                    if let Some((dp, dr)) = is_writable_ref_arg_ty(a.ty, self.items, self.types) {
                        writable_args.push((s, dp, dr));
                    }
                    arg_slots.push(s);
                }
                let may_susp = closure_call_may_suspend(closure.ty, self.types, self.cl_may_susp);
                let kind = match resolve_closure_for_suspend(self.types, closure.ty) {
                    Some((owner, id)) => MiniCallKind::Closure {
                        owner,
                        id,
                        closure_slot: cslot,
                    },
                    None => MiniCallKind::UnknownCallable {
                        closure_slot: Some(cslot),
                    },
                };
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind,
                    args: arg_slots,
                    writable_args,
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: may_susp,
                });
                dst
            }
            ExprKind::TraitCall {
                trait_ref,
                self_ty,
                method,
                args,
                ..
            } => {
                let mut arg_slots = Vec::with_capacity(args.len());
                let mut writable_args = Vec::new();
                for a in args {
                    let s = self.lower_expr(a);
                    if let Some((dp, dr)) = is_writable_ref_arg_ty(a.ty, self.items, self.types) {
                        writable_args.push((s, dp, dr));
                    }
                    arg_slots.push(s);
                }
                let may_susp = trait_call_may_suspend(
                    *trait_ref,
                    *self_ty,
                    method,
                    self.items,
                    self.types,
                    self.fn_uncond_susp,
                );
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::UnknownCallable { closure_slot: None },
                    args: arg_slots,
                    writable_args,
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: may_susp,
                });
                dst
            }
            ExprKind::DynCall { object, slot, args } => {
                let oslot = self.lower_expr(object);
                let mut arg_slots = Vec::with_capacity(args.len());
                let mut writable_args = Vec::new();
                for a in args {
                    let s = self.lower_expr(a);
                    if let Some((dp, dr)) = is_writable_ref_arg_ty(a.ty, self.items, self.types) {
                        writable_args.push((s, dp, dr));
                    }
                    arg_slots.push(s);
                }
                let may_susp = !dyn_call_is_sync_only(self.items, self.types, object.ty, *slot);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::UnknownCallable {
                        closure_slot: Some(oslot),
                    },
                    args: arg_slots,
                    writable_args,
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: may_susp,
                });
                dst
            }
            ExprKind::IndirectCall { callee, args } => {
                let cslot = self.lower_expr(callee);
                let mut arg_slots = Vec::with_capacity(args.len());
                let mut writable_args = Vec::new();
                for a in args {
                    let s = self.lower_expr(a);
                    if let Some((dp, dr)) = is_writable_ref_arg_ty(a.ty, self.items, self.types) {
                        writable_args.push((s, dp, dr));
                    }
                    arg_slots.push(s);
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Call {
                    kind: MiniCallKind::UnknownCallable {
                        closure_slot: Some(cslot),
                    },
                    args: arg_slots,
                    writable_args,
                    dst,
                    dst_carry_ptr: carry_ptr,
                    dst_carry_borrow: carry_borrow,
                    may_suspend: false,
                });
                dst
            }
            ExprKind::ForeignCall { args, .. } => {
                let mut arg_slots = Vec::with_capacity(args.len());
                for a in args {
                    arg_slots.push(self.lower_expr(a));
                }
                for &s in &arg_slots {
                    self.emit(MiniOp::Use(s));
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Intrinsic { op, args } => {
                let arg_slots: Vec<MiniSlot> = args.iter().map(|a| self.lower_expr(a)).collect();
                let dst = self.fresh_slot();
                if is_suspend_intrinsic(*op) {
                    self.emit(MiniOp::Call {
                        kind: MiniCallKind::SuspendOp,
                        args: arg_slots,
                        writable_args: Vec::new(),
                        dst,
                        dst_carry_ptr: carry_ptr,
                        dst_carry_borrow: carry_borrow,
                        may_suspend: true,
                    });
                    return dst;
                }
                match *op {
                    IntrinsicOp::VecPush | IntrinsicOp::PoolPut | IntrinsicOp::CellSet => {
                        if let (Some(&c), Some(&v)) = (arg_slots.first(), arg_slots.get(1)) {
                            self.emit(MiniOp::ContainerMutate {
                                container: c,
                                value: v,
                            });
                        }
                        self.emit(MiniOp::Assign {
                            dst,
                            rhs: MiniRhs::Clear,
                            strong: true,
                        });
                    }
                    IntrinsicOp::VecTryPush => {
                        if let (Some(&c), Some(&v)) = (arg_slots.first(), arg_slots.get(1)) {
                            self.emit(MiniOp::ContainerMutate {
                                container: c,
                                value: v,
                            });
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::ContainerRead {
                                    container: v,
                                    carry_ptr,
                                    carry_borrow,
                                    is_ref: false,
                                },
                                strong: true,
                            });
                        } else {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::Clear,
                                strong: true,
                            });
                        }
                    }
                    IntrinsicOp::CellNew
                    | IntrinsicOp::BoxDynCreate
                    | IntrinsicOp::VecIntoIter
                    | IntrinsicOp::MutexCreate
                    | IntrinsicOp::CellGet
                    | IntrinsicOp::VecPop
                    | IntrinsicOp::PoolRemove
                    | IntrinsicOp::VecIntoIterNext => {
                        if let Some(&c) = arg_slots.first() {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::ContainerRead {
                                    container: c,
                                    carry_ptr,
                                    carry_borrow,
                                    is_ref: false,
                                },
                                strong: true,
                            });
                        } else {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::Clear,
                                strong: true,
                            });
                        }
                    }
                    IntrinsicOp::CellReplace => {
                        if let Some(&c) = arg_slots.first() {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::ContainerRead {
                                    container: c,
                                    carry_ptr,
                                    carry_borrow,
                                    is_ref: false,
                                },
                                strong: true,
                            });
                            if let Some(&v) = arg_slots.get(1) {
                                self.emit(MiniOp::ContainerMutate {
                                    container: c,
                                    value: v,
                                });
                            }
                        } else {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::Clear,
                                strong: true,
                            });
                        }
                    }
                    IntrinsicOp::VecBorrow { .. }
                    | IntrinsicOp::VecSlice { .. }
                    | IntrinsicOp::PoolGet { .. }
                    | IntrinsicOp::MutexLock
                    | IntrinsicOp::MutexValue => {
                        if let Some(&c) = arg_slots.first() {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::ContainerRead {
                                    container: c,
                                    carry_ptr,
                                    carry_borrow,
                                    is_ref: true,
                                },
                                strong: true,
                            });
                        } else {
                            self.emit(MiniOp::Assign {
                                dst,
                                rhs: MiniRhs::Clear,
                                strong: true,
                            });
                        }
                    }
                    IntrinsicOp::MutexUnlock
                    | IntrinsicOp::SyncLoad
                    | IntrinsicOp::SyncStore
                    | IntrinsicOp::SyncFetchAdd
                    | IntrinsicOp::SyncCompareExchange
                    | IntrinsicOp::SyncInit
                    | IntrinsicOp::ScopedCallback
                    | IntrinsicOp::SyncLoadOrdered(_)
                    | IntrinsicOp::SyncStoreOrdered(_)
                    | IntrinsicOp::SyncFetchAddOrdered(_)
                    | IntrinsicOp::SyncExchangeOrdered(_)
                    | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                    | IntrinsicOp::CNull
                    | IntrinsicOp::CCallback
                    | IntrinsicOp::ScopeArenaNew { .. }
                    | IntrinsicOp::ScopeArenaReset
                    | IntrinsicOp::ScopePlace { .. }
                    | IntrinsicOp::ScopeTryPlace { .. }
                    | IntrinsicOp::PoolNew
                    | IntrinsicOp::PoolLen
                    | IntrinsicOp::ScopeMergeBegin { .. }
                    | IntrinsicOp::ScopeMergeCommit { .. }
                    | IntrinsicOp::ScopeMergeRollback { .. }
                    | IntrinsicOp::YieldNow
                    | IntrinsicOp::VecNew
                    | IntrinsicOp::VecLen
                    | IntrinsicOp::VecCapacity
                    | IntrinsicOp::VecReserve
                    | IntrinsicOp::VecTruncate
                    | IntrinsicOp::VecIntoIterLen
                    | IntrinsicOp::TaskScopeNew
                    | IntrinsicOp::TaskScopeWait
                    | IntrinsicOp::TaskScopeCancelWait
                    | IntrinsicOp::GoSpawn
                    | IntrinsicOp::TaskWait
                    | IntrinsicOp::TaskCancel
                    | IntrinsicOp::SelectRace
                    | IntrinsicOp::AsyncIsCancelled
                    | IntrinsicOp::TaskIsReady
                    | IntrinsicOp::AsyncBlocking
                    | IntrinsicOp::TaskGroupNew
                    | IntrinsicOp::TaskGroupCapacity
                    | IntrinsicOp::TaskGroupAvailable
                    | IntrinsicOp::TaskTryReserve
                    | IntrinsicOp::TaskReserveStart
                    | IntrinsicOp::AsyncSleepUntil
                    | IntrinsicOp::AsyncWaitI32
                    | IntrinsicOp::AsyncWakeI32
                    | IntrinsicOp::AsyncWaitI64
                    | IntrinsicOp::AsyncWakeI64
                    | IntrinsicOp::AsyncTaskScopeEpoch
                    | IntrinsicOp::AsyncWaitTaskScope
                    | IntrinsicOp::AsyncIoWait
                    | IntrinsicOp::AsyncIoClose
                    | IntrinsicOp::TryJoin
                    | IntrinsicOp::SerialExecNew => {
                        for &s in &arg_slots {
                            self.emit(MiniOp::Use(s));
                        }
                        self.emit(MiniOp::Assign {
                            dst,
                            rhs: MiniRhs::Clear,
                            strong: true,
                        });
                    }
                }
                dst
            }
            ExprKind::Closure { id, captures } => {
                let srcs: Vec<MiniSlot> = captures.iter().map(|c| self.lower_expr(c)).collect();
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Aggregate {
                        srcs,
                        closure_id: Some((self.owner_fn, id.0 as usize)),
                        carry_ptr: true,
                        carry_borrow: true,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::Adt { fields: xs, .. } | ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
                let srcs: Vec<MiniSlot> = xs.iter().map(|x| self.lower_expr(x)).collect();
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Aggregate {
                            srcs,
                            closure_id: None,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                } else {
                    for s in srcs {
                        self.emit(MiniOp::Use(s));
                    }
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                }
                dst
            }
            ExprKind::Try(inner) => {
                let islot = self.lower_expr(inner);
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let err_bb = self.new_block();
                let ok_bb = self.new_block();
                self.link(entry_bb, err_bb);
                self.link(entry_bb, ok_bb);

                self.cur_bb = Some(err_bb);
                self.unwind_frames_to(0);
                if self.cur_bb.is_some() {
                    self.emit(MiniOp::Return(islot));
                    self.cur_bb = None;
                }

                self.cur_bb = Some(ok_bb);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::CopyOrigin {
                        src: islot,
                        from_deref: false,
                        carry_ptr,
                        carry_borrow,
                    },
                    strong: true,
                });
                dst
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let cslot = self.lower_expr(cond);
                self.emit(MiniOp::Use(cslot));
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let merge_bb = self.new_block();
                self.link(entry_bb, then_bb);
                self.link(entry_bb, else_bb);

                let res_slot = self.fresh_slot();
                let mut any_reachable = false;

                self.cur_bb = Some(then_bb);
                let tslot = self.lower_expr(then);
                if let Some(end_then) = self.cur_bb {
                    self.emit(MiniOp::Assign {
                        dst: res_slot,
                        rhs: MiniRhs::CopyOrigin {
                            src: tslot,
                            from_deref: false,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                    self.link(end_then, merge_bb);
                    any_reachable = true;
                }

                self.cur_bb = Some(else_bb);
                if let Some(o) = otherwise {
                    let eslot = self.lower_expr(o);
                    if let Some(end_else) = self.cur_bb {
                        self.emit(MiniOp::Assign {
                            dst: res_slot,
                            rhs: MiniRhs::CopyOrigin {
                                src: eslot,
                                from_deref: false,
                                carry_ptr,
                                carry_borrow,
                            },
                            strong: true,
                        });
                        self.link(end_else, merge_bb);
                        any_reachable = true;
                    }
                } else {
                    self.emit(MiniOp::Assign {
                        dst: res_slot,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                    self.link(else_bb, merge_bb);
                    any_reachable = true;
                }

                self.cur_bb = if any_reachable { Some(merge_bb) } else { None };
                res_slot
            }
            ExprKind::Match { scrutinee, arms } => {
                let p = self.lower_place(scrutinee);
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let merge_bb = self.new_block();
                let res_slot = self.fresh_slot();
                let mut any_reachable = false;

                for arm in arms {
                    let arm_bb = self.new_block();
                    self.link(entry_bb, arm_bb);
                    self.cur_bb = Some(arm_bb);
                    self.bind_pat(
                        &arm.pattern,
                        p.root,
                        p.has_deref,
                        p.derefs_scope_ptr,
                        p.root_is_scope_owner,
                    );
                    for &(orig_l, guard_l) in &arm.guard_refs {
                        let dst = guard_l.0 as usize;
                        let dst_ty = self.slot_ty(dst);
                        self.emit(MiniOp::Assign {
                            dst,
                            rhs: MiniRhs::BorrowPlace {
                                base: orig_l.0 as usize,
                                base_has_deref: false,
                                derefs_scope_ptr: false,
                                base_is_scope_owner: false,
                                is_arena_ref: dst_ty
                                    .is_some_and(|t| thir_ty_is_arena_ref(t, self.types)),
                                is_shared_dyn_fn: dst_ty
                                    .is_some_and(|t| thir_ty_is_shared_dyn_fn_ref(t, self.types)),
                                carry_ptr: dst_ty.is_some_and(|t| {
                                    thir_ty_may_carry_scope_ptr(t, self.items, self.types)
                                }),
                            },
                            strong: true,
                        });
                    }
                    if let Some(g) = &arm.guard {
                        let gslot = self.lower_expr(g);
                        self.emit(MiniOp::Use(gslot));
                    }
                    let bslot = self.lower_expr(&arm.body);
                    if let Some(end_arm) = self.cur_bb {
                        self.emit(MiniOp::Assign {
                            dst: res_slot,
                            rhs: MiniRhs::CopyOrigin {
                                src: bslot,
                                from_deref: false,
                                carry_ptr,
                                carry_borrow,
                            },
                            strong: true,
                        });
                        self.link(end_arm, merge_bb);
                        any_reachable = true;
                    }
                }
                self.cur_bb = if any_reachable { Some(merge_bb) } else { None };
                res_slot
            }
            ExprKind::Block(stmts) => {
                let scope_depth = self.frames.len();
                self.frames.push(MiniScopeFrame::default());

                let mut last = None;
                let len = stmts.len();
                for (i, st) in stmts.iter().enumerate() {
                    if self.cur_bb.is_none() {
                        break;
                    }
                    match st {
                        Stmt::Let { pattern, init } => {
                            let p = self.lower_place(init);
                            self.bind_pat(
                                pattern,
                                p.root,
                                p.has_deref,
                                p.derefs_scope_ptr,
                                p.root_is_scope_owner,
                            );
                            last = None;
                        }
                        Stmt::Expr(e) => {
                            let s = self.lower_expr(e);
                            if i + 1 == len {
                                last = Some(s);
                            } else {
                                self.emit(MiniOp::Use(s));
                                last = None;
                            }
                        }
                        Stmt::Defer(d) => {
                            if let Some(top) = self.frames.last_mut() {
                                top.cleanups.push(MiniCleanup::Defer(d));
                            }
                            last = None;
                        }
                    }
                }

                let res = match last {
                    Some(s) => s,
                    None => {
                        let dst = self.fresh_slot();
                        self.emit(MiniOp::Assign {
                            dst,
                            rhs: MiniRhs::Clear,
                            strong: true,
                        });
                        dst
                    }
                };
                if self.cur_bb.is_some() {
                    self.unwind_frames_to(scope_depth);
                }
                self.frames.pop();
                res
            }
            ExprKind::Loop(body) => {
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let hdr_bb = self.new_block();
                let exit_bb = self.new_block();
                self.link(entry_bb, hdr_bb);
                let frame_depth = self.frames.len();
                self.loop_stack.push(MiniLoopFrame {
                    continue_bb: hdr_bb,
                    break_bb: exit_bb,
                    frame_depth,
                });
                self.frames.push(MiniScopeFrame::default());
                self.cur_bb = Some(hdr_bb);
                let _ = self.lower_expr(body);
                if self.cur_bb.is_some() {
                    self.unwind_frames_to(frame_depth);
                }
                self.frames.pop();
                if let Some(end_body) = self.cur_bb {
                    self.link(end_body, hdr_bb);
                }
                self.loop_stack.pop();
                self.cur_bb = Some(exit_bb);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::While { cond, body } => {
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.link(entry_bb, hdr_bb);

                self.cur_bb = Some(hdr_bb);
                let cslot = self.lower_expr(cond);
                self.emit(MiniOp::Use(cslot));
                if let Some(after_cond) = self.cur_bb {
                    self.link(after_cond, body_bb);
                    self.link(after_cond, exit_bb);
                }

                let frame_depth = self.frames.len();
                self.loop_stack.push(MiniLoopFrame {
                    continue_bb: hdr_bb,
                    break_bb: exit_bb,
                    frame_depth,
                });
                self.frames.push(MiniScopeFrame::default());
                self.cur_bb = Some(body_bb);
                let _ = self.lower_expr(body);
                if self.cur_bb.is_some() {
                    self.unwind_frames_to(frame_depth);
                }
                self.frames.pop();
                if let Some(end_body) = self.cur_bb {
                    self.link(end_body, hdr_bb);
                }
                self.loop_stack.pop();

                self.cur_bb = Some(exit_bb);
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Break(depth) => {
                if self.cur_bb.is_some() {
                    if let Some(lf) = self
                        .loop_stack
                        .len()
                        .checked_sub(1 + *depth)
                        .and_then(|i| self.loop_stack.get(i))
                        .copied()
                    {
                        self.unwind_frames_to(lf.frame_depth);
                        if let Some(from) = self.cur_bb {
                            self.link(from, lf.break_bb);
                        }
                    }
                    self.cur_bb = None;
                }
                self.fresh_slot()
            }
            ExprKind::Continue(depth) => {
                if self.cur_bb.is_some() {
                    if let Some(lf) = self
                        .loop_stack
                        .len()
                        .checked_sub(1 + *depth)
                        .and_then(|i| self.loop_stack.get(i))
                        .copied()
                    {
                        self.unwind_frames_to(lf.frame_depth);
                        if let Some(from) = self.cur_bb {
                            self.link(from, lf.continue_bb);
                        }
                    }
                    self.cur_bb = None;
                }
                self.fresh_slot()
            }
            ExprKind::Return(opt) => {
                let rslot = if let Some(e) = opt {
                    self.lower_expr(e)
                } else {
                    let s = self.fresh_slot();
                    self.emit(MiniOp::Assign {
                        dst: s,
                        rhs: MiniRhs::Clear,
                        strong: true,
                    });
                    s
                };
                if self.cur_bb.is_some() {
                    self.unwind_frames_to(0);
                    if self.cur_bb.is_some() {
                        self.emit(MiniOp::Return(rslot));
                        self.cur_bb = None;
                    }
                }
                self.fresh_slot()
            }
            ExprKind::Assign { place, op, value } => {
                let vslot = self.lower_expr(value);
                let p = self.lower_place(place);
                if op.is_some() {
                    self.emit(MiniOp::Use(p.root));
                    self.emit(MiniOp::Use(vslot));
                } else if p.has_deref {
                    self.emit(MiniOp::DerefWrite {
                        ptr: p.root,
                        value: vslot,
                    });
                } else {
                    let dst_ty = self.slot_ty(p.root).unwrap_or(place.ty);
                    let dst_ptr = thir_ty_may_carry_scope_ptr(dst_ty, self.items, self.types);
                    let dst_ref = thir_ty_may_carry_ref(dst_ty, self.items, self.types);
                    self.emit(MiniOp::Assign {
                        dst: p.root,
                        rhs: MiniRhs::CopyOrigin {
                            src: vslot,
                            from_deref: false,
                            carry_ptr: dst_ptr,
                            carry_borrow: dst_ref,
                        },
                        strong: p.is_direct_local,
                    });
                }
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Swap { left, right } => {
                let lp = self.lower_place(left);
                let rp = self.lower_place(right);
                self.emit(MiniOp::Swap {
                    left: lp.root,
                    left_deref: lp.has_deref,
                    right: rp.root,
                    right_deref: rp.has_deref,
                });
                let dst = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::Clear,
                    strong: true,
                });
                dst
            }
            ExprKind::Replace { place, value } => {
                let vslot = self.lower_expr(value);
                let p = self.lower_place(place);
                let old = self.fresh_slot();
                self.emit(MiniOp::Assign {
                    dst: old,
                    rhs: MiniRhs::CopyOrigin {
                        src: p.root,
                        from_deref: p.has_deref,
                        carry_ptr,
                        carry_borrow,
                    },
                    strong: true,
                });
                if p.has_deref {
                    self.emit(MiniOp::DerefWrite {
                        ptr: p.root,
                        value: vslot,
                    });
                } else {
                    let dst_ty = self.slot_ty(p.root).unwrap_or(place.ty);
                    let dst_ptr = thir_ty_may_carry_scope_ptr(dst_ty, self.items, self.types);
                    let dst_ref = thir_ty_may_carry_ref(dst_ty, self.items, self.types);
                    self.emit(MiniOp::Assign {
                        dst: p.root,
                        rhs: MiniRhs::CopyOrigin {
                            src: vslot,
                            from_deref: false,
                            carry_ptr: dst_ptr,
                            carry_borrow: dst_ref,
                        },
                        strong: p.is_direct_local,
                    });
                }
                old
            }
            ExprKind::Trap => {
                self.cur_bb = None;
                self.fresh_slot()
            }
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq)]
struct SlotOrigin {
    ptr_regions: BTreeSet<u32>,
    ptr_params: BTreeSet<usize>,
    ptr_captures: BTreeSet<usize>,
    borrow_regions: BTreeSet<u32>,
    borrow_from_ptr_params: BTreeSet<usize>,
    borrow_from_ptr_captures: BTreeSet<usize>,
    borrow_params: BTreeSet<usize>,
    borrow_captures: BTreeSet<usize>,
    ref_targets: BTreeSet<usize>,
}

impl SlotOrigin {
    fn union_with(&mut self, other: &Self) -> bool {
        let mut changed = false;
        changed |= extend_changed(&mut self.ptr_regions, &other.ptr_regions);
        changed |= extend_changed(&mut self.ptr_params, &other.ptr_params);
        changed |= extend_changed(&mut self.ptr_captures, &other.ptr_captures);
        changed |= extend_changed(&mut self.borrow_regions, &other.borrow_regions);
        changed |= extend_changed(
            &mut self.borrow_from_ptr_params,
            &other.borrow_from_ptr_params,
        );
        changed |= extend_changed(
            &mut self.borrow_from_ptr_captures,
            &other.borrow_from_ptr_captures,
        );
        changed |= extend_changed(&mut self.borrow_params, &other.borrow_params);
        changed |= extend_changed(&mut self.borrow_captures, &other.borrow_captures);
        changed |= extend_changed(&mut self.ref_targets, &other.ref_targets);
        changed
    }

    fn union_ptrs_from(&mut self, other: &Self) {
        self.ptr_regions.extend(other.ptr_regions.iter().copied());
        self.ptr_params.extend(other.ptr_params.iter().copied());
        self.ptr_captures.extend(other.ptr_captures.iter().copied());
    }

    fn union_borrows_from(&mut self, other: &Self) {
        self.borrow_regions
            .extend(other.borrow_regions.iter().copied());
        self.borrow_from_ptr_params
            .extend(other.borrow_from_ptr_params.iter().copied());
        self.borrow_from_ptr_captures
            .extend(other.borrow_from_ptr_captures.iter().copied());
        self.borrow_params
            .extend(other.borrow_params.iter().copied());
        self.borrow_captures
            .extend(other.borrow_captures.iter().copied());
    }

    fn promote_ptrs_to_borrows_from(&mut self, other: &Self) {
        self.borrow_regions
            .extend(other.ptr_regions.iter().copied());
        self.borrow_from_ptr_params
            .extend(other.ptr_params.iter().copied());
        self.borrow_from_ptr_captures
            .extend(other.ptr_captures.iter().copied());
    }
}

fn extend_changed<T: Ord + Copy>(dst: &mut BTreeSet<T>, src: &BTreeSet<T>) -> bool {
    let before = dst.len();
    dst.extend(src.iter().copied());
    dst.len() != before
}

#[derive(Default, Clone, PartialEq, Eq)]
struct BodyDomainSummary {
    pins_param_ptr_domain: BTreeSet<usize>,
    pins_param_borrow: BTreeSet<usize>,
    pins_capture_ptr_domain: BTreeSet<usize>,
    pins_capture_borrow: BTreeSet<usize>,

    returns_param_ptr: BTreeSet<usize>,
    returns_param_borrow_from_ptr: BTreeSet<usize>,
    returns_param_borrow: BTreeSet<usize>,
    returns_capture_ptr: BTreeSet<usize>,
    returns_capture_borrow_from_ptr: BTreeSet<usize>,
    returns_capture_borrow: BTreeSet<usize>,

    pinned_regions: BTreeSet<u32>,
    pinned_params: BTreeSet<usize>,
    returned_regions: BTreeSet<u32>,
    returned_borrow_from_ptr_params: BTreeSet<usize>,
    returned_params: BTreeSet<usize>,
}

fn transitive_targets(slots: &[SlotOrigin], start: MiniSlot) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    if start >= slots.len() {
        return out;
    }
    let mut stack: Vec<usize> = slots[start].ref_targets.iter().copied().collect();
    while let Some(t) = stack.pop() {
        if t < slots.len() && out.insert(t) {
            for &nxt in &slots[t].ref_targets {
                if !out.contains(&nxt) {
                    stack.push(nxt);
                }
            }
        }
    }
    out
}

fn gather_container(slots: &[SlotOrigin], root: MiniSlot) -> SlotOrigin {
    let mut out = slots.get(root).cloned().unwrap_or_default();
    for t in transitive_targets(slots, root) {
        out.union_with(&slots[t]);
    }
    out
}

fn gather_with_deref(slots: &[SlotOrigin], root: MiniSlot, from_deref: bool) -> SlotOrigin {
    if from_deref {
        gather_container(slots, root)
    } else {
        slots.get(root).cloned().unwrap_or_default()
    }
}

fn pin_origin(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    sum.pinned_regions
        .extend(orig.borrow_regions.iter().copied());
    sum.pins_param_ptr_domain
        .extend(orig.borrow_from_ptr_params.iter().copied());
    sum.pins_capture_ptr_domain
        .extend(orig.borrow_from_ptr_captures.iter().copied());
    sum.pinned_params.extend(orig.borrow_params.iter().copied());
    sum.pins_param_borrow
        .extend(orig.borrow_params.iter().copied());
    sum.pins_capture_borrow
        .extend(orig.borrow_captures.iter().copied());
}

fn pin_ptr_domain_of(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    sum.pinned_regions.extend(orig.ptr_regions.iter().copied());
    sum.pins_param_ptr_domain
        .extend(orig.ptr_params.iter().copied());
    sum.pins_capture_ptr_domain
        .extend(orig.ptr_captures.iter().copied());
}

fn record_return_origin(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    sum.returns_param_ptr
        .extend(orig.ptr_params.iter().copied());
    sum.returns_capture_ptr
        .extend(orig.ptr_captures.iter().copied());
    sum.returns_param_borrow_from_ptr
        .extend(orig.borrow_from_ptr_params.iter().copied());
    sum.returns_capture_borrow_from_ptr
        .extend(orig.borrow_from_ptr_captures.iter().copied());
    sum.returns_param_borrow
        .extend(orig.borrow_params.iter().copied());
    sum.returns_capture_borrow
        .extend(orig.borrow_captures.iter().copied());

    sum.returned_regions
        .extend(orig.borrow_regions.iter().copied());
    sum.returned_borrow_from_ptr_params
        .extend(orig.borrow_from_ptr_params.iter().copied());
    sum.returned_params
        .extend(orig.borrow_params.iter().copied());
}

fn analyze_cfg(
    cfg: &MiniCfg,
    init_slots: Vec<SlotOrigin>,
    fn_summaries: &[BodyDomainSummary],
    cl_summaries: &[Vec<BodyDomainSummary>],
    thir_present: &[bool],
    fn_closure_caps: &mut HashMap<(usize, usize), Vec<SlotOrigin>>,
) -> BodyDomainSummary {
    let mut sum = BodyDomainSummary::default();
    let n = cfg.blocks.len();
    if n == 0 {
        return sum;
    }

    let mut in_states: Vec<Option<Vec<SlotOrigin>>> = vec![None; n];
    in_states[0] = Some(init_slots);
    let mut worklist = vec![0usize];

    while let Some(bi) = worklist.pop() {
        let mut st = in_states[bi].clone().unwrap();
        for (oi, op) in cfg.blocks[bi].ops.iter().enumerate() {
            match op {
                MiniOp::Assign { dst, rhs, strong } => {
                    let mut next = SlotOrigin::default();
                    match rhs {
                        MiniRhs::Clear => {}
                        MiniRhs::CopyOrigin {
                            src,
                            from_deref,
                            carry_ptr,
                            carry_borrow,
                        } => {
                            let src_o = gather_with_deref(&st, *src, *from_deref);
                            if *carry_ptr {
                                next.union_ptrs_from(&src_o);
                            }
                            if *carry_borrow {
                                next.union_borrows_from(&src_o);
                            }
                            next.ref_targets = src_o.ref_targets;
                        }
                        MiniRhs::BorrowPlace {
                            base,
                            base_has_deref,
                            derefs_scope_ptr,
                            base_is_scope_owner,
                            is_arena_ref,
                            is_shared_dyn_fn,
                            carry_ptr,
                        } => {
                            let base_o = gather_with_deref(&st, *base, *base_has_deref);
                            if *base_has_deref {
                                next.ref_targets = transitive_targets(&st, *base);
                            } else {
                                next.ref_targets.insert(*base);
                            }
                            if *is_arena_ref {
                                next.union_ptrs_from(&base_o);
                            } else {
                                if !*is_shared_dyn_fn && (*derefs_scope_ptr || *base_is_scope_owner)
                                {
                                    next.promote_ptrs_to_borrows_from(&base_o);
                                }
                                next.union_borrows_from(&base_o);
                                if *is_shared_dyn_fn || *carry_ptr {
                                    next.union_ptrs_from(&base_o);
                                }
                            }
                        }
                        MiniRhs::ScopePlace {
                            value,
                            arena_region,
                            owner_slot,
                            carry_borrow,
                        } => {
                            if let Some(r) = arena_region {
                                next.ptr_regions.insert(*r);
                            }
                            if let Some(os) = owner_slot
                                && let Some(oo) = st.get(*os)
                            {
                                next.union_ptrs_from(oo);
                            }
                            let vo = gather_container(&st, *value);
                            next.union_ptrs_from(&vo);
                            if *carry_borrow {
                                next.union_borrows_from(&vo);
                            }
                        }
                        MiniRhs::Aggregate {
                            srcs,
                            closure_id,
                            carry_ptr,
                            carry_borrow,
                        } => {
                            if let Some(cid) = closure_id {
                                let entry = fn_closure_caps
                                    .entry(*cid)
                                    .or_insert_with(|| vec![SlotOrigin::default(); srcs.len()]);
                                if entry.len() < srcs.len() {
                                    entry.resize(srcs.len(), SlotOrigin::default());
                                }
                                for (i, &s) in srcs.iter().enumerate() {
                                    let co = gather_container(&st, s);
                                    entry[i].union_with(&co);
                                }
                            }
                            for &s in srcs {
                                let so = gather_container(&st, s);
                                if *carry_ptr {
                                    next.union_ptrs_from(&so);
                                }
                                if *carry_borrow {
                                    next.union_borrows_from(&so);
                                }
                                next.ref_targets.extend(so.ref_targets.iter().copied());
                            }
                        }
                        MiniRhs::ContainerRead {
                            container,
                            carry_ptr,
                            carry_borrow,
                            is_ref,
                        } => {
                            let co = gather_container(&st, *container);
                            if *carry_ptr {
                                next.union_ptrs_from(&co);
                            }
                            if *carry_borrow {
                                next.union_borrows_from(&co);
                            }
                            if *is_ref {
                                next.ref_targets = transitive_targets(&st, *container);
                                next.ref_targets.insert(*container);
                            } else {
                                next.ref_targets = co.ref_targets;
                            }
                        }
                    }
                    if *dst < st.len() {
                        if *strong {
                            st[*dst] = next;
                        } else {
                            st[*dst].union_with(&next);
                        }
                    }
                }
                MiniOp::DerefWrite { ptr, value } => {
                    let vo = gather_container(&st, *value);
                    for t in transitive_targets(&st, *ptr) {
                        st[t].union_with(&vo);
                    }
                }
                MiniOp::ContainerMutate { container, value } => {
                    let vo = gather_container(&st, *value);
                    let mut targets = transitive_targets(&st, *container);
                    targets.insert(*container);
                    for t in targets {
                        if t < st.len() {
                            st[t].union_with(&vo);
                        }
                    }
                }
                MiniOp::Swap {
                    left,
                    left_deref,
                    right,
                    right_deref,
                } => {
                    let lo = gather_with_deref(&st, *left, *left_deref);
                    let ro = gather_with_deref(&st, *right, *right_deref);
                    if *left_deref {
                        for t in transitive_targets(&st, *left) {
                            st[t].union_with(&ro);
                        }
                    } else if *left < st.len() {
                        st[*left].union_with(&ro);
                    }
                    if *right_deref {
                        for t in transitive_targets(&st, *right) {
                            st[t].union_with(&lo);
                        }
                    } else if *right < st.len() {
                        st[*right].union_with(&lo);
                    }
                }
                MiniOp::Use(_) => {}
                MiniOp::Return(slot) => {
                    let orig = gather_container(&st, *slot);
                    record_return_origin(&mut sum, &orig);
                }
                MiniOp::Call {
                    kind,
                    args,
                    writable_args,
                    dst,
                    dst_carry_ptr,
                    dst_carry_borrow,
                    may_suspend,
                } => {
                    // 1. If this call may suspend, pin all live slots, passed args, and closure env.
                    if *may_suspend {
                        if let Some(live_slots) = cfg.call_live_during.get(&(bi, oi)) {
                            for &ls in live_slots {
                                if let Some(lo) = st.get(ls) {
                                    pin_origin(&mut sum, lo);
                                }
                            }
                        }
                        for &a in args {
                            let ao = gather_container(&st, a);
                            pin_origin(&mut sum, &ao);
                        }
                        match kind {
                            MiniCallKind::Closure { closure_slot, .. }
                            | MiniCallKind::UnknownCallable {
                                closure_slot: Some(closure_slot),
                            } => {
                                let co = gather_container(&st, *closure_slot);
                                pin_origin(&mut sum, &co);
                            }
                            MiniCallKind::Direct { .. }
                            | MiniCallKind::UnknownCallable { closure_slot: None }
                            | MiniCallKind::SuspendOp
                            | MiniCallKind::GoSpawn { .. } => {}
                        }
                    }

                    // 2. Interprocedural propagation + compute return origins for `dst`.
                    let mut dst_orig = SlotOrigin::default();
                    let arg_origs: Vec<SlotOrigin> =
                        args.iter().map(|&a| gather_container(&st, a)).collect();

                    match kind {
                        MiniCallKind::Direct {
                            callee,
                            invoked_closure_args,
                        } => {
                            let cidx = callee.0 as usize;
                            if thir_present.get(cidx).copied().unwrap_or(false) {
                                let csum = &fn_summaries[cidx];
                                if *may_suspend {
                                    for &pidx in &csum.pins_param_ptr_domain {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            pin_ptr_domain_of(&mut sum, ao);
                                        }
                                    }
                                    for &pidx in &csum.pins_param_borrow {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            pin_origin(&mut sum, ao);
                                        }
                                    }
                                    for &(owner, cid) in invoked_closure_args {
                                        if let Some(cl_sum) =
                                            cl_summaries.get(owner).and_then(|v| v.get(cid))
                                            && let Some(caps) = fn_closure_caps.get(&(owner, cid))
                                        {
                                            for &cap_i in &cl_sum.pins_capture_ptr_domain {
                                                if let Some(co) = caps.get(cap_i) {
                                                    pin_ptr_domain_of(&mut sum, co);
                                                }
                                            }
                                            for &cap_i in &cl_sum.pins_capture_borrow {
                                                if let Some(co) = caps.get(cap_i) {
                                                    pin_origin(&mut sum, co);
                                                }
                                            }
                                        }
                                    }
                                }
                                for &pidx in &csum.returns_param_ptr {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_ptr
                                    {
                                        dst_orig.union_ptrs_from(ao);
                                    }
                                }
                                for &pidx in &csum.returns_param_borrow_from_ptr {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_borrow
                                    {
                                        dst_orig.promote_ptrs_to_borrows_from(ao);
                                    }
                                }
                                for &pidx in &csum.returns_param_borrow {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_borrow
                                    {
                                        dst_orig.union_borrows_from(ao);
                                    }
                                }
                            } else {
                                // Body-less or uninferred callee: conservatively propagate args.
                                for ao in &arg_origs {
                                    if *dst_carry_ptr {
                                        dst_orig.union_ptrs_from(ao);
                                    }
                                    if *dst_carry_borrow {
                                        dst_orig.union_borrows_from(ao);
                                        dst_orig.promote_ptrs_to_borrows_from(ao);
                                    }
                                }
                            }
                        }
                        MiniCallKind::Closure {
                            owner,
                            id,
                            closure_slot,
                        } => {
                            if let Some(csum) = cl_summaries.get(*owner).and_then(|v| v.get(*id)) {
                                for &pidx in &csum.pins_param_ptr_domain {
                                    if let Some(ao) = arg_origs.get(pidx) {
                                        pin_ptr_domain_of(&mut sum, ao);
                                    }
                                }
                                for &pidx in &csum.pins_param_borrow {
                                    if let Some(ao) = arg_origs.get(pidx) {
                                        pin_origin(&mut sum, ao);
                                    }
                                }
                                if let Some(caps) = fn_closure_caps.get(&(*owner, *id)) {
                                    for &cidx in &csum.pins_capture_ptr_domain {
                                        if let Some(co) = caps.get(cidx) {
                                            pin_ptr_domain_of(&mut sum, co);
                                        }
                                    }
                                    for &cidx in &csum.pins_capture_borrow {
                                        if let Some(co) = caps.get(cidx) {
                                            pin_origin(&mut sum, co);
                                        }
                                    }
                                    for &cidx in &csum.returns_capture_ptr {
                                        if let Some(co) = caps.get(cidx)
                                            && *dst_carry_ptr
                                        {
                                            dst_orig.union_ptrs_from(co);
                                        }
                                    }
                                    for &cidx in &csum.returns_capture_borrow_from_ptr {
                                        if let Some(co) = caps.get(cidx)
                                            && *dst_carry_borrow
                                        {
                                            dst_orig.promote_ptrs_to_borrows_from(co);
                                        }
                                    }
                                    for &cidx in &csum.returns_capture_borrow {
                                        if let Some(co) = caps.get(cidx)
                                            && *dst_carry_borrow
                                        {
                                            dst_orig.union_borrows_from(co);
                                        }
                                    }
                                } else {
                                    let env = gather_container(&st, *closure_slot);
                                    if !csum.pins_capture_ptr_domain.is_empty() {
                                        pin_ptr_domain_of(&mut sum, &env);
                                    }
                                    if !csum.pins_capture_borrow.is_empty() {
                                        pin_origin(&mut sum, &env);
                                    }
                                }
                                for &pidx in &csum.returns_param_ptr {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_ptr
                                    {
                                        dst_orig.union_ptrs_from(ao);
                                    }
                                }
                                for &pidx in &csum.returns_param_borrow_from_ptr {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_borrow
                                    {
                                        dst_orig.promote_ptrs_to_borrows_from(ao);
                                    }
                                }
                                for &pidx in &csum.returns_param_borrow {
                                    if let Some(ao) = arg_origs.get(pidx)
                                        && *dst_carry_borrow
                                    {
                                        dst_orig.union_borrows_from(ao);
                                    }
                                }
                            }
                        }
                        MiniCallKind::UnknownCallable { closure_slot } => {
                            for ao in &arg_origs {
                                if *dst_carry_ptr {
                                    dst_orig.union_ptrs_from(ao);
                                }
                                if *dst_carry_borrow {
                                    dst_orig.union_borrows_from(ao);
                                    dst_orig.promote_ptrs_to_borrows_from(ao);
                                }
                            }
                            if let Some(cs) = closure_slot {
                                let co = gather_container(&st, *cs);
                                if *dst_carry_ptr {
                                    dst_orig.union_ptrs_from(&co);
                                }
                                if *dst_carry_borrow {
                                    dst_orig.union_borrows_from(&co);
                                    dst_orig.promote_ptrs_to_borrows_from(&co);
                                }
                            }
                        }
                        MiniCallKind::SuspendOp => {
                            for ao in &arg_origs {
                                if *dst_carry_ptr {
                                    dst_orig.union_ptrs_from(ao);
                                }
                                if *dst_carry_borrow {
                                    dst_orig.union_borrows_from(ao);
                                }
                            }
                        }
                        MiniCallKind::GoSpawn {
                            owner,
                            id,
                            capture_slots,
                        } => {
                            let cap_origs: Vec<SlotOrigin> = capture_slots
                                .iter()
                                .map(|&c| gather_container(&st, c))
                                .collect();
                            // Any borrow captured into a spawned `go` task is pinned (`spec/async.md §13.3`).
                            for co in &cap_origs {
                                pin_origin(&mut sum, co);
                            }
                            if let Some(csum) = cl_summaries.get(*owner).and_then(|v| v.get(*id)) {
                                for &cidx in &csum.pins_capture_ptr_domain {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_ptr_domain_of(&mut sum, co);
                                    }
                                }
                                for &cidx in &csum.pins_capture_borrow {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_origin(&mut sum, co);
                                    }
                                }
                                for &cidx in &csum.returns_capture_borrow_from_ptr {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_ptr_domain_of(&mut sum, co);
                                    }
                                }
                                for &cidx in &csum.returns_capture_ptr {
                                    if let Some(co) = cap_origs.get(cidx)
                                        && *dst_carry_ptr
                                    {
                                        dst_orig.union_ptrs_from(co);
                                    }
                                }
                                for &cidx in &csum.returns_capture_borrow {
                                    if let Some(co) = cap_origs.get(cidx)
                                        && *dst_carry_borrow
                                    {
                                        dst_orig.union_borrows_from(co);
                                    }
                                }
                            }
                        }
                    }

                    // Propagate helper mutations into writable `&mut`/`&Cell`/`&Mutex` args.
                    if !writable_args.is_empty() {
                        let mut combined = SlotOrigin::default();
                        for ao in &arg_origs {
                            combined.union_with(ao);
                        }
                        for &(wslot, want_ptr, want_ref) in writable_args {
                            let mut targets = transitive_targets(&st, wslot);
                            targets.insert(wslot);
                            for t in targets {
                                if t < st.len() {
                                    if want_ptr {
                                        st[t].union_ptrs_from(&combined);
                                    }
                                    if want_ref {
                                        st[t].union_borrows_from(&combined);
                                    }
                                }
                            }
                        }
                    }

                    if *dst < st.len() {
                        st[*dst] = dst_orig;
                    }
                }
            }
        }

        for &succ in &cfg.blocks[bi].succs {
            if succ >= n {
                continue;
            }
            match &mut in_states[succ] {
                None => {
                    in_states[succ] = Some(st.clone());
                    worklist.push(succ);
                }
                Some(existing) => {
                    let mut grew = false;
                    for (e, s) in existing.iter_mut().zip(&st) {
                        if e.union_with(s) {
                            grew = true;
                        }
                    }
                    if grew {
                        worklist.push(succ);
                    }
                }
            }
        }
    }

    sum
}

/// Program-wide THIR-backed domain borrow dependency summaries.
pub(crate) struct ProgramDomainBorrowAnalysis {
    fn_profiles: Vec<Vec<ParamDomainProfile>>,
    fn_summaries: Vec<BodyDomainSummary>,
    thir_present: Vec<bool>,
}

impl ProgramDomainBorrowAnalysis {
    pub(crate) fn compute(
        items: &Items<'_>,
        types: &Types,
        thir_fns: &[Option<ThirFn>],
        summaries: &[ModuleSuspendSummary],
        fn_uncond_susp: &[bool],
        cl_may_susp: &[Vec<bool>],
    ) -> Self {
        let num_fns = items.fns.len();
        let mut fn_profiles: Vec<Vec<ParamDomainProfile>> = Vec::with_capacity(num_fns);
        let mut thir_present = vec![false; num_fns];
        let mut fn_cfgs: Vec<Option<(MiniCfg, Vec<SlotOrigin>)>> = Vec::with_capacity(num_fns);
        let mut cl_cfgs: Vec<Vec<(MiniCfg, Vec<SlotOrigin>)>> = Vec::with_capacity(num_fns);

        for (fi, fdecl) in items.fns.iter().enumerate() {
            let mut profiles = Vec::with_capacity(fdecl.params.len());
            for p in &fdecl.params {
                let mut prof = ParamDomainProfile::default();
                let mut seen = Vec::new();
                collect_param_domain_profile(
                    p.ty, fdecl, items, types, None, None, &mut prof, &mut seen,
                );
                profiles.push(prof);
            }
            if let Some(tf) = &thir_fns[fi] {
                thir_present[fi] = true;
                let local_tys: Vec<Ty> = tf.locals.iter().map(|l| l.ty).collect();
                let cfg = MiniCfgBuilder::build(
                    fi,
                    items,
                    types,
                    summaries,
                    fn_uncond_susp,
                    cl_may_susp,
                    &local_tys,
                    &[],
                    &tf.body,
                );
                let mut init = vec![SlotOrigin::default(); cfg.num_slots];
                for (pidx, (&lid, prof)) in tf.params.iter().zip(&profiles).enumerate() {
                    let slot = lid.0 as usize;
                    if slot < init.len() {
                        init[slot]
                            .ptr_regions
                            .extend(prof.scope_ptr_regions.iter().copied());
                        let pty = local_tys[slot];
                        if !prof.scope_ptr_regions.is_empty()
                            || thir_ty_may_carry_scope_ptr(pty, items, types)
                        {
                            init[slot].ptr_params.insert(pidx);
                        }
                        init[slot]
                            .borrow_regions
                            .extend(prof.direct_borrow_regions.iter().copied());
                        if prof.may_carry_borrow() {
                            init[slot].borrow_params.insert(pidx);
                        }
                    }
                }
                fn_cfgs.push(Some((cfg, init)));

                let mut closures_for_fn = Vec::with_capacity(tf.closures.len());
                for cl in &tf.closures {
                    let cl_local_tys: Vec<Ty> = cl.locals.iter().map(|l| l.ty).collect();
                    let cl_cfg = MiniCfgBuilder::build(
                        fi,
                        items,
                        types,
                        summaries,
                        fn_uncond_susp,
                        cl_may_susp,
                        &cl_local_tys,
                        &cl.capture_tys,
                        &cl.body,
                    );
                    let mut cl_init = vec![SlotOrigin::default(); cl_cfg.num_slots];
                    for (pidx, &lid) in cl.params.iter().enumerate() {
                        let slot = lid.0 as usize;
                        if slot < cl_init.len() {
                            let pty = cl_local_tys[slot];
                            let mut prof = ParamDomainProfile::default();
                            let mut seen = Vec::new();
                            collect_param_domain_profile(
                                pty, fdecl, items, types, None, None, &mut prof, &mut seen,
                            );
                            cl_init[slot]
                                .ptr_regions
                                .extend(prof.scope_ptr_regions.iter().copied());
                            if !prof.scope_ptr_regions.is_empty()
                                || thir_ty_may_carry_scope_ptr(pty, items, types)
                            {
                                cl_init[slot].ptr_params.insert(pidx);
                            }
                            cl_init[slot]
                                .borrow_regions
                                .extend(prof.direct_borrow_regions.iter().copied());
                            if prof.may_carry_borrow() {
                                cl_init[slot].borrow_params.insert(pidx);
                            }
                        }
                    }
                    let cap_base = cl_local_tys.len();
                    for (ci, &cty) in cl.capture_tys.iter().enumerate() {
                        let slot = cap_base + ci;
                        if slot < cl_init.len() {
                            let mut prof = ParamDomainProfile::default();
                            let mut seen = Vec::new();
                            collect_param_domain_profile(
                                cty, fdecl, items, types, None, None, &mut prof, &mut seen,
                            );
                            cl_init[slot]
                                .ptr_regions
                                .extend(prof.scope_ptr_regions.iter().copied());
                            if !prof.scope_ptr_regions.is_empty()
                                || thir_ty_may_carry_scope_ptr(cty, items, types)
                            {
                                cl_init[slot].ptr_captures.insert(ci);
                            }
                            cl_init[slot]
                                .borrow_regions
                                .extend(prof.direct_borrow_regions.iter().copied());
                            if prof.may_carry_borrow() {
                                cl_init[slot].borrow_captures.insert(ci);
                            }
                        }
                    }
                    closures_for_fn.push((cl_cfg, cl_init));
                }
                cl_cfgs.push(closures_for_fn);
            } else {
                fn_cfgs.push(None);
                cl_cfgs.push(Vec::new());
            }
            fn_profiles.push(profiles);
        }

        let mut fn_summaries = vec![BodyDomainSummary::default(); num_fns];
        let mut cl_summaries: Vec<Vec<BodyDomainSummary>> = cl_cfgs
            .iter()
            .map(|cs| vec![BodyDomainSummary::default(); cs.len()])
            .collect();
        let mut fn_closure_caps: HashMap<(usize, usize), Vec<SlotOrigin>> = HashMap::new();

        // Monotone interprocedural fixed-point iteration over all functions and closures.
        let mut changed = true;
        while changed {
            changed = false;
            for fi in 0..num_fns {
                for ci in 0..cl_cfgs[fi].len() {
                    let (cfg, init) = &cl_cfgs[fi][ci];
                    let next = analyze_cfg(
                        cfg,
                        init.clone(),
                        &fn_summaries,
                        &cl_summaries,
                        &thir_present,
                        &mut fn_closure_caps,
                    );
                    if cl_summaries[fi][ci] != next {
                        cl_summaries[fi][ci] = next;
                        changed = true;
                    }
                }
                if let Some((cfg, init)) = &fn_cfgs[fi] {
                    let next = analyze_cfg(
                        cfg,
                        init.clone(),
                        &fn_summaries,
                        &cl_summaries,
                        &thir_present,
                        &mut fn_closure_caps,
                    );
                    if fn_summaries[fi] != next {
                        fn_summaries[fi] = next;
                        changed = true;
                    }
                }
            }
        }

        Self {
            fn_profiles,
            fn_summaries,
            thir_present,
        }
    }

    pub(crate) fn deps_for_fn(
        &self,
        fidx: usize,
        fdecl: &FnDecl<'_>,
        items: &Items<'_>,
        types: &Types,
        may_suspend: bool,
        suspend_conditions: &[EffectiveSuspendCondition],
    ) -> Vec<EffectiveDomainBorrowDep> {
        let profiles = &self.fn_profiles[fidx];
        let result_is_opaque = matches!(
            types.data(types.shallow(fdecl.result)),
            TyData::OpaqueReturn { .. } | TyData::ImplCallable { .. }
        );
        let mut result_prof = ParamDomainProfile::default();
        {
            let mut seen = Vec::new();
            collect_param_domain_profile(
                fdecl.result,
                fdecl,
                items,
                types,
                None,
                None,
                &mut result_prof,
                &mut seen,
            );
        }
        let result_may_carry_borrow = result_is_opaque || result_prof.may_carry_borrow();

        if !self.thir_present[fidx] {
            // Body-less declarations and compile-time-only (`Type`) functions have no runtime body.
            let uses_ct = fdecl
                .params
                .iter()
                .any(|p| matches!(types.data(p.ty), TyData::Type))
                || matches!(types.data(fdecl.result), TyData::Type);
            if uses_ct || matches!(fdecl.ast.body, ast::FunctionBody::Declaration) {
                return Vec::new();
            }
            // Sound fallback only if THIR inference failed on a partial/unloaded input.
            let mut out = Vec::new();
            if may_suspend || !suspend_conditions.is_empty() {
                for (pidx, prof) in profiles.iter().enumerate() {
                    for &region in &prof.scope_ptr_regions {
                        out.push(EffectiveDomainBorrowDep::DomainParam { region });
                    }
                    for &region in &prof.direct_borrow_regions {
                        out.push(EffectiveDomainBorrowDep::DomainParam { region });
                    }
                    emit_param_deps(pidx, prof, &mut out);
                }
            }
            if result_is_opaque {
                for (pidx, prof) in profiles.iter().enumerate() {
                    if prof.may_carry_borrow() || !prof.scope_ptr_regions.is_empty() {
                        out.push(EffectiveDomainBorrowDep::OpaqueReturn {
                            from_param: Some(pidx),
                        });
                    }
                }
            } else if result_may_carry_borrow {
                for (pidx, prof) in profiles.iter().enumerate() {
                    if prof.may_carry_borrow() {
                        out.push(EffectiveDomainBorrowDep::ResultPayload { param_index: pidx });
                    }
                }
            }
            out.sort();
            out.dedup();
            return out;
        }

        let summary = &self.fn_summaries[fidx];
        let mut out = Vec::new();
        for &region in &summary.pinned_regions {
            out.push(EffectiveDomainBorrowDep::DomainParam { region });
        }
        for &pidx in &summary.pinned_params {
            if let Some(prof) = profiles.get(pidx) {
                emit_param_deps(pidx, prof, &mut out);
            }
        }
        if result_is_opaque {
            let mut ret_params = summary.returned_params.clone();
            ret_params.extend(summary.returned_borrow_from_ptr_params.iter().copied());
            for pidx in &ret_params {
                out.push(EffectiveDomainBorrowDep::OpaqueReturn {
                    from_param: Some(*pidx),
                });
            }
            if !summary.returned_regions.is_empty() && ret_params.is_empty() {
                out.push(EffectiveDomainBorrowDep::OpaqueReturn { from_param: None });
            }
        } else if result_may_carry_borrow {
            for &pidx in &summary.returned_params {
                out.push(EffectiveDomainBorrowDep::ResultPayload { param_index: pidx });
            }
            for &pidx in &summary.returned_borrow_from_ptr_params {
                out.push(EffectiveDomainBorrowDep::ResultPayload { param_index: pidx });
            }
        }

        out.sort();
        out.dedup();
        out
    }
}

fn emit_param_deps(
    pidx: usize,
    prof: &ParamDomainProfile,
    out: &mut Vec<EffectiveDomainBorrowDep>,
) {
    for &tp in &prof.type_params {
        out.push(EffectiveDomainBorrowDep::GenericParam {
            param_index: pidx,
            type_param: tp,
        });
    }
    if prof.has_closure {
        out.push(EffectiveDomainBorrowDep::ClosureCapture { param_index: pidx });
    }
    if prof.has_container {
        out.push(EffectiveDomainBorrowDep::ContainerParam { param_index: pidx });
    }
    if prof.has_dyn {
        out.push(EffectiveDomainBorrowDep::DynSlot { param_index: pidx });
    }
    if prof.has_ref {
        out.push(EffectiveDomainBorrowDep::BorrowParam { param_index: pidx });
    }
}
