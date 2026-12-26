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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn with_words(num_words: usize) -> Self {
        Self {
            words: vec![0; num_words],
        }
    }

    fn clear(&mut self) {
        self.words.fill(0);
    }

    fn copy_from(&mut self, other: &Self) {
        self.words.clear();
        self.words.extend_from_slice(&other.words);
    }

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

    fn pop_first(&mut self) -> Option<usize> {
        for (wi, word) in self.words.iter_mut().enumerate() {
            if *word != 0 {
                let tz = word.trailing_zeros() as usize;
                *word &= *word - 1;
                return Some(wi * 64 + tz);
            }
        }
        None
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

/// Monotone bitset with an inline 64-bit fast path and normalized heap spillover for bits >= 64.
/// Because bits are never removed, `hi` is `Some(v)` iff at least one bit >= 64 is set and
/// `v.last()` is always non-zero, making structural equality exact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SmallBitSet {
    lo: u64,
    hi: Option<Box<BitSet>>,
}

impl SmallBitSet {
    #[inline]
    fn is_empty(&self) -> bool {
        self.lo == 0 && self.hi.is_none()
    }

    #[inline]
    fn insert(&mut self, bit: usize) -> bool {
        if bit < 64 {
            let mask = 1u64 << bit;
            let changed = (self.lo & mask) == 0;
            self.lo |= mask;
            changed
        } else {
            self.hi
                .get_or_insert_with(Default::default)
                .insert(bit - 64)
        }
    }

    #[inline]
    fn contains(&self, bit: usize) -> bool {
        if bit < 64 {
            (self.lo & (1u64 << bit)) != 0
        } else if let Some(hi) = &self.hi {
            let w = (bit - 64) / 64;
            w < hi.words.len() && (hi.words[w] & (1u64 << ((bit - 64) % 64))) != 0
        } else {
            false
        }
    }

    #[inline]
    fn union_with(&mut self, other: &Self) -> bool {
        let next_lo = self.lo | other.lo;
        let mut changed = next_lo != self.lo;
        self.lo = next_lo;
        if let Some(src_hi) = &other.hi {
            let dst_hi = self.hi.get_or_insert_with(Default::default);
            changed |= dst_hi.union_with(src_hi);
        }
        changed
    }

    #[inline]
    fn union_u64_and_overflow(&mut self, lo: u64, overflow: Option<&BitSet>) {
        self.lo |= lo;
        if let Some(ov) = overflow {
            for (wi, &word) in ov.words.iter().enumerate() {
                if word == 0 {
                    continue;
                }
                if wi == 0 {
                    self.lo |= word;
                } else {
                    let dst_hi = self.hi.get_or_insert_with(Default::default);
                    let hw = wi - 1;
                    if hw >= dst_hi.words.len() {
                        dst_hi.words.resize(hw + 1, 0);
                    }
                    dst_hi.words[hw] |= word;
                }
            }
        }
    }

    #[inline]
    fn for_each(&self, mut f: impl FnMut(usize)) {
        let mut rem = self.lo;
        while rem != 0 {
            let tz = rem.trailing_zeros() as usize;
            f(tz);
            rem &= rem - 1;
        }
        if let Some(hi) = &self.hi {
            for (wi, &word) in hi.words.iter().enumerate() {
                let mut rem = word;
                while rem != 0 {
                    let tz = rem.trailing_zeros() as usize;
                    f(64 + wi * 64 + tz);
                    rem &= rem - 1;
                }
            }
        }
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
        TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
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

/// Per-analysis memoization table for `may_carry_ref` and `may_carry_scope_ptr`,
/// keyed by canonicalized `Ty(u32)` index.
///
/// Only cycle-free results (or top-level queries with empty `seen`) are cached so
/// recursive ADTs yield results bit-for-bit identical to uncached traversal while
/// nested generic pipelines (e.g. 18-layer `Map<...>`) resolve in O(1) amortized time.
#[derive(Default)]
struct TyCarryCache {
    /// Entry encoding per `Ty(u32)`:
    /// - bit 0: `ref` cached
    /// - bit 1: `ref` value
    /// - bit 2: `scope_ptr` cached
    /// - bit 3: `scope_ptr` value
    entries: Vec<u8>,
}

impl TyCarryCache {
    const REF_KNOWN: u8 = 1 << 0;
    const REF_VAL: u8 = 1 << 1;
    const PTR_KNOWN: u8 = 1 << 2;
    const PTR_VAL: u8 = 1 << 3;

    #[inline]
    fn get_ref(&self, ty: Ty) -> Option<bool> {
        let b = *self.entries.get(ty.0 as usize)?;
        if (b & Self::REF_KNOWN) != 0 {
            Some((b & Self::REF_VAL) != 0)
        } else {
            None
        }
    }

    #[inline]
    fn set_ref(&mut self, ty: Ty, val: bool) {
        let idx = ty.0 as usize;
        if idx >= self.entries.len() {
            self.entries.resize(idx + 1, 0);
        }
        let bits = Self::REF_KNOWN | if val { Self::REF_VAL } else { 0 };
        self.entries[idx] = (self.entries[idx] & !(Self::REF_KNOWN | Self::REF_VAL)) | bits;
    }

    #[inline]
    fn get_ptr(&self, ty: Ty) -> Option<bool> {
        let b = *self.entries.get(ty.0 as usize)?;
        if (b & Self::PTR_KNOWN) != 0 {
            Some((b & Self::PTR_VAL) != 0)
        } else {
            None
        }
    }

    #[inline]
    fn set_ptr(&mut self, ty: Ty, val: bool) {
        let idx = ty.0 as usize;
        if idx >= self.entries.len() {
            self.entries.resize(idx + 1, 0);
        }
        let bits = Self::PTR_KNOWN | if val { Self::PTR_VAL } else { 0 };
        self.entries[idx] = (self.entries[idx] & !(Self::PTR_KNOWN | Self::PTR_VAL)) | bits;
    }

    fn may_carry_ref(&mut self, ty: Ty, items: &Items<'_>, types: &Types) -> bool {
        let ty = types.shallow(ty);
        if let Some(v) = self.get_ref(ty) {
            return v;
        }
        let mut seen = Vec::new();
        let mut hit_cycle = false;
        let res = self.may_carry_ref_in(ty, items, types, None, &mut seen, &mut hit_cycle);
        self.set_ref(ty, res);
        res
    }

    fn may_carry_ref_in(
        &mut self,
        ty: Ty,
        items: &Items<'_>,
        types: &Types,
        ty_subst: Option<&[Ty]>,
        seen: &mut Vec<Ty>,
        hit_cycle: &mut bool,
    ) -> bool {
        let ty = types.shallow(ty);
        if let TyData::Param(tp) = *types.data(ty)
            && let Some(subst) = ty_subst
        {
            return subst
                .get(tp as usize)
                .is_some_and(|&m| self.may_carry_ref_in(m, items, types, None, seen, hit_cycle));
        }
        if ty_subst.is_none()
            && let Some(v) = self.get_ref(ty)
        {
            return v;
        }
        if seen.contains(&ty) {
            *hit_cycle = true;
            return false;
        }
        seen.push(ty);
        let mut sub_cycle = false;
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
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => elems
                .iter()
                .any(|&e| self.may_carry_ref_in(e, items, types, ty_subst, seen, &mut sub_cycle)),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => {
                self.may_carry_ref_in(*element, items, types, ty_subst, seen, &mut sub_cycle)
            }
            TyData::ErrorUnion { ok, err } => {
                self.may_carry_ref_in(*ok, items, types, ty_subst, seen, &mut sub_cycle)
                    || self.may_carry_ref_in(*err, items, types, ty_subst, seen, &mut sub_cycle)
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
                    v.fields.iter().any(|f| {
                        self.may_carry_ref_in(
                            f.ty,
                            items,
                            types,
                            Some(&mapped_args),
                            seen,
                            &mut sub_cycle,
                        )
                    })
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
                    self.may_carry_ref_in(*inner, items, types, ty_subst, seen, &mut sub_cycle)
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
        if ty_subst.is_none() && !sub_cycle {
            self.set_ref(ty, res);
        }
        *hit_cycle |= sub_cycle;
        res
    }

    fn may_carry_scope_ptr(&mut self, ty: Ty, items: &Items<'_>, types: &Types) -> bool {
        let ty = types.shallow(ty);
        if let Some(v) = self.get_ptr(ty) {
            return v;
        }
        let mut seen = Vec::new();
        let mut hit_cycle = false;
        let res = self.may_carry_scope_ptr_in(ty, items, types, None, &mut seen, &mut hit_cycle);
        self.set_ptr(ty, res);
        res
    }

    fn may_carry_scope_ptr_in(
        &mut self,
        ty: Ty,
        items: &Items<'_>,
        types: &Types,
        ty_subst: Option<&[Ty]>,
        seen: &mut Vec<Ty>,
        hit_cycle: &mut bool,
    ) -> bool {
        let ty = types.shallow(ty);
        if let TyData::Param(tp) = *types.data(ty)
            && let Some(subst) = ty_subst
        {
            return subst.get(tp as usize).is_some_and(|&m| {
                self.may_carry_scope_ptr_in(m, items, types, None, seen, hit_cycle)
            });
        }
        if ty_subst.is_none()
            && let Some(v) = self.get_ptr(ty)
        {
            return v;
        }
        if seen.contains(&ty) {
            *hit_cycle = true;
            return false;
        }
        seen.push(ty);
        let mut sub_cycle = false;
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
                self.may_carry_scope_ptr_in(*pointee, items, types, ty_subst, seen, &mut sub_cycle)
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
                | OpaqueKind::AsyncTaskReservation { result: inner, .. } => self
                    .may_carry_scope_ptr_in(*inner, items, types, ty_subst, seen, &mut sub_cycle),
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup => false,
            },
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => elems.iter().any(|&e| {
                self.may_carry_scope_ptr_in(e, items, types, ty_subst, seen, &mut sub_cycle)
            }),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => {
                self.may_carry_scope_ptr_in(*element, items, types, ty_subst, seen, &mut sub_cycle)
            }
            TyData::ErrorUnion { ok, err } => {
                self.may_carry_scope_ptr_in(*ok, items, types, ty_subst, seen, &mut sub_cycle)
                    || self.may_carry_scope_ptr_in(
                        *err,
                        items,
                        types,
                        ty_subst,
                        seen,
                        &mut sub_cycle,
                    )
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
                            self.may_carry_scope_ptr_in(
                                f.ty,
                                items,
                                types,
                                Some(&mapped_args),
                                seen,
                                &mut sub_cycle,
                            )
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
        if ty_subst.is_none() && !sub_cycle {
            self.set_ptr(ty, res);
        }
        *hit_cycle |= sub_cycle;
        res
    }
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
            | TyData::Union { .. }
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
        | TyData::Union { .. }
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

fn is_writable_ref_arg_ty(
    ty: Ty,
    items: &Items<'_>,
    types: &Types,
    ty_cache: &mut TyCarryCache,
) -> Option<(bool, bool)> {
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
    let dst_ptr = ty_cache.may_carry_scope_ptr(pointee, items, types);
    let dst_ref = ty_cache.may_carry_ref(pointee, items, types);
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
    /// Reachable blocks in Reverse Post-Order (optimal for forward dataflow).
    rpo_order: Vec<usize>,
    /// Map from block index to RPO rank (`usize::MAX` if unreachable from block 0).
    rpo_rank: Vec<usize>,
    /// True iff at least one emitted `MiniOp::Call` has `may_suspend == true`.
    has_suspend_call: bool,
    /// Precomputed slots live *during* each suspending `MiniOp::Call` (at `(block_idx, op_idx)`),
    /// excluding `call.dst`.
    call_live_during: HashMap<(usize, usize), Vec<MiniSlot>>,
}

impl MiniCfg {
    fn compute_rpo(blocks: &[MiniBlock]) -> (Vec<usize>, Vec<usize>) {
        let n = blocks.len();
        let mut visited = vec![false; n];
        let mut postorder = Vec::with_capacity(n);
        let mut stack: Vec<(usize, usize)> = Vec::new();
        if n > 0 {
            visited[0] = true;
            stack.push((0, 0));
        }
        while let Some((u, edge_idx)) = stack.last_mut() {
            let u_val = *u;
            let succs = &blocks[u_val].succs;
            if *edge_idx < succs.len() {
                let v = succs[*edge_idx];
                *edge_idx += 1;
                if v < n && !visited[v] {
                    visited[v] = true;
                    stack.push((v, 0));
                }
            } else {
                postorder.push(u_val);
                stack.pop();
            }
        }
        postorder.reverse();
        let mut rpo_rank = vec![usize::MAX; n];
        for (rank, &bb) in postorder.iter().enumerate() {
            rpo_rank[bb] = rank;
        }
        (postorder, rpo_rank)
    }

    fn compute_liveness(&mut self) {
        if !self.has_suspend_call {
            return;
        }
        let n = self.blocks.len();
        let words = self.num_slots.div_ceil(64);
        let mut live_in: Vec<BitSet> = vec![BitSet::with_words(words); n];
        let mut live_out: Vec<BitSet> = vec![BitSet::with_words(words); n];
        let mut out = BitSet::with_words(words);
        let mut cur = BitSet::with_words(words);

        let mut changed = true;
        while changed {
            changed = false;
            for &bi in self.rpo_order.iter().rev() {
                out.clear();
                for &succ in &self.blocks[bi].succs {
                    if succ < n {
                        out.union_with(&live_in[succ]);
                    }
                }
                cur.copy_from(&out);
                for op in self.blocks[bi].ops.iter().rev() {
                    if let Some(d) = op.strong_def() {
                        cur.remove(d);
                    }
                    op.for_each_use(|u| {
                        cur.insert(u);
                    });
                }
                if live_out[bi] != out {
                    live_out[bi].copy_from(&out);
                }
                if live_in[bi] != cur {
                    live_in[bi].copy_from(&cur);
                    changed = true;
                }
            }
        }

        self.call_live_during.clear();
        for &bi in &self.rpo_order {
            cur.copy_from(&live_out[bi]);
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
    continue_bb: Option<usize>,
    break_bb: usize,
    dst: Option<usize>,
    frame_depth: usize,
}

struct MiniCfgBuilder<'a, 'c> {
    owner_fn: usize,
    items: &'a Items<'a>,
    types: &'a Types,
    ty_cache: &'c mut TyCarryCache,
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
    has_suspend_call: bool,
}

impl<'a, 'c> MiniCfgBuilder<'a, 'c> {
    #[allow(clippy::too_many_arguments)]
    fn build(
        owner_fn: usize,
        items: &'a Items<'a>,
        types: &'a Types,
        ty_cache: &'c mut TyCarryCache,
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
            ty_cache,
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
            has_suspend_call: false,
        };
        let tail = b.lower_expr(body);
        if b.cur_bb.is_some() {
            b.unwind_frames_to(0);
            if b.cur_bb.is_some() {
                b.emit(MiniOp::Return(tail));
                b.cur_bb = None;
            }
        }
        let (rpo_order, rpo_rank) = MiniCfg::compute_rpo(&b.blocks);
        let mut cfg = MiniCfg {
            num_slots: b.next_slot,
            blocks: b.blocks,
            rpo_order,
            rpo_rank,
            has_suspend_call: b.has_suspend_call,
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
            if matches!(
                op,
                MiniOp::Call {
                    may_suspend: true,
                    ..
                }
            ) {
                self.has_suspend_call = true;
            }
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
            | ExprKind::ArrayRepeat(_)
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
            | ExprKind::LabeledBlock(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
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
                let carry_ptr = self
                    .ty_cache
                    .may_carry_scope_ptr(dst_ty, self.items, self.types);
                let carry_borrow = self.ty_cache.may_carry_ref(dst_ty, self.items, self.types);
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
                let carry_ptr = self
                    .ty_cache
                    .may_carry_scope_ptr(dst_ty, self.items, self.types);
                self.emit(MiniOp::Assign {
                    dst,
                    rhs: MiniRhs::BorrowPlace {
                        base: src,
                        base_has_deref: has_deref,
                        derefs_scope_ptr,
                        base_is_scope_owner: root_is_scope_owner,
                        is_arena_ref: thir_ty_is_arena_ref(dst_ty, self.types),
                        is_shared_dyn_fn: thir_ty_is_shared_dyn_fn_ref(dst_ty, self.types),
                        carry_ptr,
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
        let carry_ptr = self
            .ty_cache
            .may_carry_scope_ptr(expr.ty, self.items, self.types);
        let carry_borrow = self.ty_cache.may_carry_ref(expr.ty, self.items, self.types);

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
                    if let Some((dp, dr)) =
                        is_writable_ref_arg_ty(a.ty, self.items, self.types, self.ty_cache)
                    {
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
                    if let Some((dp, dr)) =
                        is_writable_ref_arg_ty(a.ty, self.items, self.types, self.ty_cache)
                    {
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
                    if let Some((dp, dr)) =
                        is_writable_ref_arg_ty(a.ty, self.items, self.types, self.ty_cache)
                    {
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
                    if let Some((dp, dr)) =
                        is_writable_ref_arg_ty(a.ty, self.items, self.types, self.ty_cache)
                    {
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
                    if let Some((dp, dr)) =
                        is_writable_ref_arg_ty(a.ty, self.items, self.types, self.ty_cache)
                    {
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
            ExprKind::ArrayRepeat(x) => {
                let src = self.lower_expr(x);
                let dst = self.fresh_slot();
                if carry_ptr || carry_borrow {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::Aggregate {
                            srcs: vec![src],
                            closure_id: None,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: true,
                    });
                } else {
                    self.emit(MiniOp::Use(src));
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
                        let g_carry_ptr = dst_ty.is_some_and(|t| {
                            self.ty_cache.may_carry_scope_ptr(t, self.items, self.types)
                        });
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
                                carry_ptr: g_carry_ptr,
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
            ExprKind::LabeledBlock(body) => {
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let dst = self.fresh_slot();
                let exit_bb = self.new_block();
                let frame_depth = self.frames.len();
                self.loop_stack.push(MiniLoopFrame {
                    continue_bb: None,
                    break_bb: exit_bb,
                    dst: Some(dst),
                    frame_depth,
                });
                self.cur_bb = Some(entry_bb);
                let bslot = self.lower_expr(body);
                if let Some(end_body) = self.cur_bb {
                    self.emit(MiniOp::Assign {
                        dst,
                        rhs: MiniRhs::CopyOrigin {
                            src: bslot,
                            from_deref: false,
                            carry_ptr,
                            carry_borrow,
                        },
                        strong: false,
                    });
                    self.link(end_body, exit_bb);
                }
                self.loop_stack.pop();
                let exit_reachable = self.blocks.iter().any(|b| b.succs.contains(&exit_bb));
                self.cur_bb = if exit_reachable { Some(exit_bb) } else { None };
                dst
            }
            ExprKind::Loop(body) => {
                let Some(entry_bb) = self.cur_bb else {
                    return self.fresh_slot();
                };
                let dst = self.fresh_slot();
                let hdr_bb = self.new_block();
                let exit_bb = self.new_block();
                self.link(entry_bb, hdr_bb);
                let frame_depth = self.frames.len();
                self.loop_stack.push(MiniLoopFrame {
                    continue_bb: Some(hdr_bb),
                    break_bb: exit_bb,
                    dst: Some(dst),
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
                    continue_bb: Some(hdr_bb),
                    break_bb: exit_bb,
                    dst: None,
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
            ExprKind::Break(depth, val_opt) => {
                if self.cur_bb.is_some() {
                    if let Some(lf) = self
                        .loop_stack
                        .len()
                        .checked_sub(1 + *depth)
                        .and_then(|i| self.loop_stack.get(i))
                        .copied()
                    {
                        if let Some(val) = val_opt {
                            let vslot = self.lower_expr(val);
                            if let Some(dst) = lf.dst
                                && self.cur_bb.is_some()
                            {
                                let val_carry_ptr = self
                                    .ty_cache
                                    .may_carry_scope_ptr(val.ty, self.items, self.types);
                                let val_carry_borrow =
                                    self.ty_cache.may_carry_ref(val.ty, self.items, self.types);
                                self.emit(MiniOp::Assign {
                                    dst,
                                    rhs: MiniRhs::CopyOrigin {
                                        src: vslot,
                                        from_deref: false,
                                        carry_ptr: val_carry_ptr,
                                        carry_borrow: val_carry_borrow,
                                    },
                                    strong: false,
                                });
                            }
                        }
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
                        && let Some(cont_bb) = lf.continue_bb
                    {
                        self.unwind_frames_to(lf.frame_depth);
                        if let Some(from) = self.cur_bb {
                            self.link(from, cont_bb);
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
                    let dst_ptr = self
                        .ty_cache
                        .may_carry_scope_ptr(dst_ty, self.items, self.types);
                    let dst_ref = self.ty_cache.may_carry_ref(dst_ty, self.items, self.types);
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
                    let dst_ptr = self
                        .ty_cache
                        .may_carry_scope_ptr(dst_ty, self.items, self.types);
                    let dst_ref = self.ty_cache.may_carry_ref(dst_ty, self.items, self.types);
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
struct SlotOriginOverflow {
    ptr_regions: BitSet,
    ptr_params: BitSet,
    ptr_captures: BitSet,
    borrow_regions: BitSet,
    borrow_from_ptr_params: BitSet,
    borrow_from_ptr_captures: BitSet,
    borrow_params: BitSet,
    borrow_captures: BitSet,
}

#[derive(Default, Clone, PartialEq, Eq)]
struct SlotOrigin {
    ptr_regions: u64,
    ptr_params: u64,
    ptr_captures: u64,
    borrow_regions: u64,
    borrow_from_ptr_params: u64,
    borrow_from_ptr_captures: u64,
    borrow_params: u64,
    borrow_captures: u64,
    overflow: Option<Box<SlotOriginOverflow>>,
    ref_targets: SmallBitSet,
}

impl SlotOrigin {
    #[inline]
    fn insert_ptr_region(&mut self, r: u32) {
        let idx = r as usize;
        if idx < 64 {
            self.ptr_regions |= 1u64 << idx;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .ptr_regions
                .insert(idx);
        }
    }

    #[inline]
    fn insert_ptr_param(&mut self, p: usize) {
        if p < 64 {
            self.ptr_params |= 1u64 << p;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .ptr_params
                .insert(p);
        }
    }

    #[inline]
    fn insert_ptr_capture(&mut self, c: usize) {
        if c < 64 {
            self.ptr_captures |= 1u64 << c;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .ptr_captures
                .insert(c);
        }
    }

    #[inline]
    fn insert_borrow_region(&mut self, r: u32) {
        let idx = r as usize;
        if idx < 64 {
            self.borrow_regions |= 1u64 << idx;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .borrow_regions
                .insert(idx);
        }
    }

    #[inline]
    fn insert_borrow_param(&mut self, p: usize) {
        if p < 64 {
            self.borrow_params |= 1u64 << p;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .borrow_params
                .insert(p);
        }
    }

    #[inline]
    fn insert_borrow_capture(&mut self, c: usize) {
        if c < 64 {
            self.borrow_captures |= 1u64 << c;
        } else {
            self.overflow
                .get_or_insert_with(Default::default)
                .borrow_captures
                .insert(c);
        }
    }

    #[inline]
    fn union_with(&mut self, other: &Self) -> bool {
        let mut changed = false;
        macro_rules! or_u64 {
            ($field:ident) => {
                let next = self.$field | other.$field;
                if next != self.$field {
                    self.$field = next;
                    changed = true;
                }
            };
        }
        or_u64!(ptr_regions);
        or_u64!(ptr_params);
        or_u64!(ptr_captures);
        or_u64!(borrow_regions);
        or_u64!(borrow_from_ptr_params);
        or_u64!(borrow_from_ptr_captures);
        or_u64!(borrow_params);
        or_u64!(borrow_captures);
        if let Some(ov) = &other.overflow {
            let dst = self.overflow.get_or_insert_with(Default::default);
            changed |= dst.ptr_regions.union_with(&ov.ptr_regions);
            changed |= dst.ptr_params.union_with(&ov.ptr_params);
            changed |= dst.ptr_captures.union_with(&ov.ptr_captures);
            changed |= dst.borrow_regions.union_with(&ov.borrow_regions);
            changed |= dst
                .borrow_from_ptr_params
                .union_with(&ov.borrow_from_ptr_params);
            changed |= dst
                .borrow_from_ptr_captures
                .union_with(&ov.borrow_from_ptr_captures);
            changed |= dst.borrow_params.union_with(&ov.borrow_params);
            changed |= dst.borrow_captures.union_with(&ov.borrow_captures);
        }
        changed |= self.ref_targets.union_with(&other.ref_targets);
        changed
    }

    #[inline]
    fn union_ptrs_from(&mut self, other: &Self) {
        self.ptr_regions |= other.ptr_regions;
        self.ptr_params |= other.ptr_params;
        self.ptr_captures |= other.ptr_captures;
        if let Some(ov) = &other.overflow {
            let dst = self.overflow.get_or_insert_with(Default::default);
            dst.ptr_regions.union_with(&ov.ptr_regions);
            dst.ptr_params.union_with(&ov.ptr_params);
            dst.ptr_captures.union_with(&ov.ptr_captures);
        }
    }

    #[inline]
    fn union_borrows_from(&mut self, other: &Self) {
        self.borrow_regions |= other.borrow_regions;
        self.borrow_from_ptr_params |= other.borrow_from_ptr_params;
        self.borrow_from_ptr_captures |= other.borrow_from_ptr_captures;
        self.borrow_params |= other.borrow_params;
        self.borrow_captures |= other.borrow_captures;
        if let Some(ov) = &other.overflow {
            let dst = self.overflow.get_or_insert_with(Default::default);
            dst.borrow_regions.union_with(&ov.borrow_regions);
            dst.borrow_from_ptr_params
                .union_with(&ov.borrow_from_ptr_params);
            dst.borrow_from_ptr_captures
                .union_with(&ov.borrow_from_ptr_captures);
            dst.borrow_params.union_with(&ov.borrow_params);
            dst.borrow_captures.union_with(&ov.borrow_captures);
        }
    }

    #[inline]
    fn promote_ptrs_to_borrows_from(&mut self, other: &Self) {
        self.borrow_regions |= other.ptr_regions;
        self.borrow_from_ptr_params |= other.ptr_params;
        self.borrow_from_ptr_captures |= other.ptr_captures;
        if let Some(ov) = &other.overflow {
            let dst = self.overflow.get_or_insert_with(Default::default);
            dst.borrow_regions.union_with(&ov.ptr_regions);
            dst.borrow_from_ptr_params.union_with(&ov.ptr_params);
            dst.borrow_from_ptr_captures.union_with(&ov.ptr_captures);
        }
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct BodyDomainSummary {
    pins_param_ptr_domain: SmallBitSet,
    pins_param_borrow: SmallBitSet,
    pins_capture_ptr_domain: SmallBitSet,
    pins_capture_borrow: SmallBitSet,

    returns_param_ptr: SmallBitSet,
    returns_param_borrow_from_ptr: SmallBitSet,
    returns_param_borrow: SmallBitSet,
    returns_capture_ptr: SmallBitSet,
    returns_capture_borrow_from_ptr: SmallBitSet,
    returns_capture_borrow: SmallBitSet,

    pinned_regions: SmallBitSet,
    pinned_params: SmallBitSet,
    returned_regions: SmallBitSet,
    returned_borrow_from_ptr_params: SmallBitSet,
    returned_params: SmallBitSet,
}

fn transitive_targets(slots: &[SlotOrigin], start: MiniSlot) -> SmallBitSet {
    let mut out = SmallBitSet::default();
    if start >= slots.len() || slots[start].ref_targets.is_empty() {
        return out;
    }
    let mut stack: Vec<usize> = Vec::new();
    slots[start].ref_targets.for_each(|t| stack.push(t));
    while let Some(t) = stack.pop() {
        if t < slots.len() && out.insert(t) {
            slots[t].ref_targets.for_each(|nxt| {
                if !out.contains(nxt) {
                    stack.push(nxt);
                }
            });
        }
    }
    out
}

#[inline]
fn gather_container(slots: &[SlotOrigin], root: MiniSlot) -> SlotOrigin {
    let Some(base) = slots.get(root) else {
        return SlotOrigin::default();
    };
    let mut out = base.clone();
    if !base.ref_targets.is_empty() {
        let targets = transitive_targets(slots, root);
        targets.for_each(|t| {
            out.union_with(&slots[t]);
        });
    }
    out
}

#[inline]
fn gather_with_deref(slots: &[SlotOrigin], root: MiniSlot, from_deref: bool) -> SlotOrigin {
    if from_deref {
        gather_container(slots, root)
    } else {
        slots.get(root).cloned().unwrap_or_default()
    }
}

#[inline]
fn pin_origin(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    let ov = orig.overflow.as_deref();
    sum.pinned_regions
        .union_u64_and_overflow(orig.borrow_regions, ov.map(|o| &o.borrow_regions));
    sum.pins_param_ptr_domain.union_u64_and_overflow(
        orig.borrow_from_ptr_params,
        ov.map(|o| &o.borrow_from_ptr_params),
    );
    sum.pins_capture_ptr_domain.union_u64_and_overflow(
        orig.borrow_from_ptr_captures,
        ov.map(|o| &o.borrow_from_ptr_captures),
    );
    sum.pinned_params
        .union_u64_and_overflow(orig.borrow_params, ov.map(|o| &o.borrow_params));
    sum.pins_param_borrow
        .union_u64_and_overflow(orig.borrow_params, ov.map(|o| &o.borrow_params));
    sum.pins_capture_borrow
        .union_u64_and_overflow(orig.borrow_captures, ov.map(|o| &o.borrow_captures));
}

#[inline]
fn pin_ptr_domain_of(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    let ov = orig.overflow.as_deref();
    sum.pinned_regions
        .union_u64_and_overflow(orig.ptr_regions, ov.map(|o| &o.ptr_regions));
    sum.pins_param_ptr_domain
        .union_u64_and_overflow(orig.ptr_params, ov.map(|o| &o.ptr_params));
    sum.pins_capture_ptr_domain
        .union_u64_and_overflow(orig.ptr_captures, ov.map(|o| &o.ptr_captures));
}

#[inline]
fn record_return_origin(sum: &mut BodyDomainSummary, orig: &SlotOrigin) {
    let ov = orig.overflow.as_deref();
    sum.returns_param_ptr
        .union_u64_and_overflow(orig.ptr_params, ov.map(|o| &o.ptr_params));
    sum.returns_capture_ptr
        .union_u64_and_overflow(orig.ptr_captures, ov.map(|o| &o.ptr_captures));
    sum.returns_param_borrow_from_ptr.union_u64_and_overflow(
        orig.borrow_from_ptr_params,
        ov.map(|o| &o.borrow_from_ptr_params),
    );
    sum.returns_capture_borrow_from_ptr.union_u64_and_overflow(
        orig.borrow_from_ptr_captures,
        ov.map(|o| &o.borrow_from_ptr_captures),
    );
    sum.returns_param_borrow
        .union_u64_and_overflow(orig.borrow_params, ov.map(|o| &o.borrow_params));
    sum.returns_capture_borrow
        .union_u64_and_overflow(orig.borrow_captures, ov.map(|o| &o.borrow_captures));

    sum.returned_regions
        .union_u64_and_overflow(orig.borrow_regions, ov.map(|o| &o.borrow_regions));
    sum.returned_borrow_from_ptr_params.union_u64_and_overflow(
        orig.borrow_from_ptr_params,
        ov.map(|o| &o.borrow_from_ptr_params),
    );
    sum.returned_params
        .union_u64_and_overflow(orig.borrow_params, ov.map(|o| &o.borrow_params));
}

#[allow(clippy::too_many_arguments)]
fn analyze_cfg(
    cfg: &MiniCfg,
    init_slots: &[SlotOrigin],
    fn_summaries: &[BodyDomainSummary],
    cl_summaries: &[Vec<BodyDomainSummary>],
    thir_present: &[bool],
    fn_closure_caps: &mut HashMap<(usize, usize), Vec<SlotOrigin>>,
    caps_grew: &mut Vec<(usize, usize)>,
) -> BodyDomainSummary {
    let mut sum = BodyDomainSummary::default();
    let n = cfg.blocks.len();
    if n == 0 || cfg.rpo_order.is_empty() {
        return sum;
    }

    let mut in_states: Vec<Option<Vec<SlotOrigin>>> = vec![None; n];
    in_states[0] = Some(init_slots.to_vec());
    let mut pending = BitSet::with_words(cfg.rpo_order.len().div_ceil(64));
    pending.insert(cfg.rpo_rank[0]);
    let mut st: Vec<SlotOrigin> = Vec::with_capacity(init_slots.len());
    let mut arg_origs: Vec<SlotOrigin> = Vec::new();

    while let Some(rank) = pending.pop_first() {
        let bi = cfg.rpo_order[rank];
        st.clone_from(in_states[bi].as_ref().unwrap());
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
                                next.insert_ptr_region(*r);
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
                                let is_new = !fn_closure_caps.contains_key(cid);
                                let entry = fn_closure_caps
                                    .entry(*cid)
                                    .or_insert_with(|| vec![SlotOrigin::default(); srcs.len()]);
                                let mut entry_changed = is_new;
                                if entry.len() < srcs.len() {
                                    entry.resize(srcs.len(), SlotOrigin::default());
                                    entry_changed = true;
                                }
                                for (i, &s) in srcs.iter().enumerate() {
                                    let co = gather_container(&st, s);
                                    if entry[i].union_with(&co) {
                                        entry_changed = true;
                                    }
                                }
                                if entry_changed {
                                    caps_grew.push(*cid);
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
                                next.ref_targets.union_with(&so.ref_targets);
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
                    let targets = transitive_targets(&st, *ptr);
                    targets.for_each(|t| {
                        st[t].union_with(&vo);
                    });
                }
                MiniOp::ContainerMutate { container, value } => {
                    let vo = gather_container(&st, *value);
                    let mut targets = transitive_targets(&st, *container);
                    targets.insert(*container);
                    targets.for_each(|t| {
                        if t < st.len() {
                            st[t].union_with(&vo);
                        }
                    });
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
                        let targets = transitive_targets(&st, *left);
                        targets.for_each(|t| {
                            st[t].union_with(&ro);
                        });
                    } else if *left < st.len() {
                        st[*left].union_with(&ro);
                    }
                    if *right_deref {
                        let targets = transitive_targets(&st, *right);
                        targets.for_each(|t| {
                            st[t].union_with(&lo);
                        });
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
                    arg_origs.clear();
                    for &a in args {
                        arg_origs.push(gather_container(&st, a));
                    }

                    match kind {
                        MiniCallKind::Direct {
                            callee,
                            invoked_closure_args,
                        } => {
                            let cidx = callee.0 as usize;
                            if thir_present.get(cidx).copied().unwrap_or(false) {
                                let csum = &fn_summaries[cidx];
                                if *may_suspend {
                                    csum.pins_param_ptr_domain.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            pin_ptr_domain_of(&mut sum, ao);
                                        }
                                    });
                                    csum.pins_param_borrow.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            pin_origin(&mut sum, ao);
                                        }
                                    });
                                    for &(owner, cid) in invoked_closure_args {
                                        if let Some(cl_sum) =
                                            cl_summaries.get(owner).and_then(|v| v.get(cid))
                                            && let Some(caps) = fn_closure_caps.get(&(owner, cid))
                                        {
                                            cl_sum.pins_capture_ptr_domain.for_each(|cap_i| {
                                                if let Some(co) = caps.get(cap_i) {
                                                    pin_ptr_domain_of(&mut sum, co);
                                                }
                                            });
                                            cl_sum.pins_capture_borrow.for_each(|cap_i| {
                                                if let Some(co) = caps.get(cap_i) {
                                                    pin_origin(&mut sum, co);
                                                }
                                            });
                                        }
                                    }
                                }
                                if *dst_carry_ptr {
                                    csum.returns_param_ptr.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.union_ptrs_from(ao);
                                        }
                                    });
                                }
                                if *dst_carry_borrow {
                                    csum.returns_param_borrow_from_ptr.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.promote_ptrs_to_borrows_from(ao);
                                        }
                                    });
                                    csum.returns_param_borrow.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.union_borrows_from(ao);
                                        }
                                    });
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
                                csum.pins_param_ptr_domain.for_each(|pidx| {
                                    if let Some(ao) = arg_origs.get(pidx) {
                                        pin_ptr_domain_of(&mut sum, ao);
                                    }
                                });
                                csum.pins_param_borrow.for_each(|pidx| {
                                    if let Some(ao) = arg_origs.get(pidx) {
                                        pin_origin(&mut sum, ao);
                                    }
                                });
                                if let Some(caps) = fn_closure_caps.get(&(*owner, *id)) {
                                    csum.pins_capture_ptr_domain.for_each(|cidx| {
                                        if let Some(co) = caps.get(cidx) {
                                            pin_ptr_domain_of(&mut sum, co);
                                        }
                                    });
                                    csum.pins_capture_borrow.for_each(|cidx| {
                                        if let Some(co) = caps.get(cidx) {
                                            pin_origin(&mut sum, co);
                                        }
                                    });
                                    if *dst_carry_ptr {
                                        csum.returns_capture_ptr.for_each(|cidx| {
                                            if let Some(co) = caps.get(cidx) {
                                                dst_orig.union_ptrs_from(co);
                                            }
                                        });
                                    }
                                    if *dst_carry_borrow {
                                        csum.returns_capture_borrow_from_ptr.for_each(|cidx| {
                                            if let Some(co) = caps.get(cidx) {
                                                dst_orig.promote_ptrs_to_borrows_from(co);
                                            }
                                        });
                                        csum.returns_capture_borrow.for_each(|cidx| {
                                            if let Some(co) = caps.get(cidx) {
                                                dst_orig.union_borrows_from(co);
                                            }
                                        });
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
                                if *dst_carry_ptr {
                                    csum.returns_param_ptr.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.union_ptrs_from(ao);
                                        }
                                    });
                                }
                                if *dst_carry_borrow {
                                    csum.returns_param_borrow_from_ptr.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.promote_ptrs_to_borrows_from(ao);
                                        }
                                    });
                                    csum.returns_param_borrow.for_each(|pidx| {
                                        if let Some(ao) = arg_origs.get(pidx) {
                                            dst_orig.union_borrows_from(ao);
                                        }
                                    });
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
                                csum.pins_capture_ptr_domain.for_each(|cidx| {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_ptr_domain_of(&mut sum, co);
                                    }
                                });
                                csum.pins_capture_borrow.for_each(|cidx| {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_origin(&mut sum, co);
                                    }
                                });
                                csum.returns_capture_borrow_from_ptr.for_each(|cidx| {
                                    if let Some(co) = cap_origs.get(cidx) {
                                        pin_ptr_domain_of(&mut sum, co);
                                    }
                                });
                                if *dst_carry_ptr {
                                    csum.returns_capture_ptr.for_each(|cidx| {
                                        if let Some(co) = cap_origs.get(cidx) {
                                            dst_orig.union_ptrs_from(co);
                                        }
                                    });
                                }
                                if *dst_carry_borrow {
                                    csum.returns_capture_borrow.for_each(|cidx| {
                                        if let Some(co) = cap_origs.get(cidx) {
                                            dst_orig.union_borrows_from(co);
                                        }
                                    });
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
                            targets.for_each(|t| {
                                if t < st.len() {
                                    if want_ptr {
                                        st[t].union_ptrs_from(&combined);
                                    }
                                    if want_ref {
                                        st[t].union_borrows_from(&combined);
                                    }
                                }
                            });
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
            let succ_rank = cfg.rpo_rank[succ];
            if succ_rank == usize::MAX {
                continue;
            }
            match &mut in_states[succ] {
                None => {
                    in_states[succ] = Some(st.clone());
                    pending.insert(succ_rank);
                }
                Some(existing) => {
                    let mut grew = false;
                    for (e, s) in existing.iter_mut().zip(&st) {
                        if e.union_with(s) {
                            grew = true;
                        }
                    }
                    if grew {
                        pending.insert(succ_rank);
                    }
                }
            }
        }
    }

    sum
}

/// Collects direct function callees and resolved closure owners referenced by a THIR expression.
fn collect_thir_call_deps(
    expr: &Expr,
    types: &Types,
    out_callees: &mut Vec<usize>,
    out_closure_owners: &mut Vec<usize>,
) {
    match &expr.kind {
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::PoolNew
        | ExprKind::TaskScopeNew
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Continue(_)
        | ExprKind::Trap => {}
        ExprKind::Field { base, .. }
        | ExprKind::TupleField { base, .. }
        | ExprKind::Deref(base)
        | ExprKind::ScopeDeref { ptr: base, .. }
        | ExprKind::ScopePlace { value: base, .. }
        | ExprKind::ScopeTryPlace { value: base, .. }
        | ExprKind::UnsizeDyn { expr: base, .. }
        | ExprKind::PoolLen { pool: base }
        | ExprKind::ScopeMerge { body: base, .. }
        | ExprKind::CellNew { value: base }
        | ExprKind::CellGet { cell: base }
        | ExprKind::Borrow { place: base, .. }
        | ExprKind::AddrOf { place: base, .. }
        | ExprKind::PtrCast { operand: base }
        | ExprKind::UnsafeBlock(base)
        | ExprKind::SyncBlock(base)
        | ExprKind::SerialBlock { body: base, .. }
        | ExprKind::TaskWait(base)
        | ExprKind::TaskCancel(base)
        | ExprKind::Len(base)
        | ExprKind::ArrayRepeat(base)
        | ExprKind::Unary { operand: base, .. }
        | ExprKind::Convert { operand: base }
        | ExprKind::ErrorInject { value: base, .. }
        | ExprKind::UnionInject { value: base }
        | ExprKind::Try(base)
        | ExprKind::CtEval(base)
        | ExprKind::LabeledBlock(base)
        | ExprKind::Loop(base) => {
            collect_thir_call_deps(base, types, out_callees, out_closure_owners);
        }
        ExprKind::TaskTryReserve { group, .. } => {
            if let Some(g) = group {
                collect_thir_call_deps(g, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Return(opt) | ExprKind::Break(_, opt) => {
            if let Some(e) = opt {
                collect_thir_call_deps(e, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Index { base: a, index: b }
        | ExprKind::PoolPut { pool: a, value: b }
        | ExprKind::PoolGet {
            pool: a, key: b, ..
        }
        | ExprKind::PoolRemove { pool: a, key: b }
        | ExprKind::CellSet { cell: a, value: b }
        | ExprKind::CellReplace { cell: a, value: b }
        | ExprKind::PtrAdd { ptr: a, count: b }
        | ExprKind::Binary { lhs: a, rhs: b, .. }
        | ExprKind::Logical { lhs: a, rhs: b, .. }
        | ExprKind::While { cond: a, body: b }
        | ExprKind::Assign {
            place: a, value: b, ..
        }
        | ExprKind::Swap { left: a, right: b }
        | ExprKind::Replace { place: a, value: b } => {
            collect_thir_call_deps(a, types, out_callees, out_closure_owners);
            collect_thir_call_deps(b, types, out_callees, out_closure_owners);
        }
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            collect_thir_call_deps(place, types, out_callees, out_closure_owners);
            if let Some(s) = start {
                collect_thir_call_deps(s, types, out_callees, out_closure_owners);
            }
            if let Some(e) = end {
                collect_thir_call_deps(e, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::ForClose { close_fn, body, .. } => {
            if let Some(cf) = close_fn {
                out_callees.push(cf.0 as usize);
            }
            collect_thir_call_deps(body, types, out_callees, out_closure_owners);
        }
        ExprKind::Go { captures, .. }
        | ExprKind::Closure { captures, .. }
        | ExprKind::Adt {
            fields: captures, ..
        }
        | ExprKind::Tuple(captures)
        | ExprKind::Array(captures)
        | ExprKind::ForeignCall { args: captures, .. }
        | ExprKind::Intrinsic { args: captures, .. }
        | ExprKind::TraitCall { args: captures, .. } => {
            for e in captures {
                collect_thir_call_deps(e, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::TaskReserveStart {
            reservation,
            captures,
            ..
        } => {
            collect_thir_call_deps(reservation, types, out_callees, out_closure_owners);
            for e in captures {
                collect_thir_call_deps(e, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Select { arms } => {
            for arm in arms {
                for c in &arm.captures {
                    collect_thir_call_deps(c, types, out_callees, out_closure_owners);
                }
                collect_thir_call_deps(&arm.handler, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Call { callee, args, .. } => {
            out_callees.push(callee.0 as usize);
            for a in args {
                if let Some((owner, _)) = resolve_closure_for_suspend(types, a.ty) {
                    out_closure_owners.push(owner);
                }
                collect_thir_call_deps(a, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::ClosureCall { closure, args, .. } => {
            if let Some((owner, _)) = resolve_closure_for_suspend(types, closure.ty) {
                out_closure_owners.push(owner);
            }
            collect_thir_call_deps(closure, types, out_callees, out_closure_owners);
            for a in args {
                collect_thir_call_deps(a, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::IndirectCall { callee: head, args }
        | ExprKind::DynCall {
            object: head, args, ..
        } => {
            collect_thir_call_deps(head, types, out_callees, out_closure_owners);
            for a in args {
                collect_thir_call_deps(a, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            collect_thir_call_deps(cond, types, out_callees, out_closure_owners);
            collect_thir_call_deps(then, types, out_callees, out_closure_owners);
            if let Some(o) = otherwise {
                collect_thir_call_deps(o, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_thir_call_deps(scrutinee, types, out_callees, out_closure_owners);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_thir_call_deps(g, types, out_callees, out_closure_owners);
                }
                collect_thir_call_deps(&arm.body, types, out_callees, out_closure_owners);
            }
        }
        ExprKind::Block(stmts) => {
            for st in stmts {
                match st {
                    Stmt::Let { init: e, .. } | Stmt::Expr(e) | Stmt::Defer(e) => {
                        collect_thir_call_deps(e, types, out_callees, out_closure_owners);
                    }
                }
            }
        }
    }
}

/// Identifies a body participating in the interprocedural fixed-point worklist.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BodyNode {
    Fn(usize),
    Closure(usize, usize),
}

/// Program-wide THIR-backed domain borrow dependency summaries.
pub(crate) struct ProgramDomainBorrowAnalysis {
    fn_profiles: Vec<Vec<ParamDomainProfile>>,
    fn_summaries: Vec<BodyDomainSummary>,
    thir_present: Vec<bool>,
}

#[cfg(test)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct DomainAnalysisTiming {
    pub(crate) total_ns: u128,
    pub(crate) cfg_build_ns: u128,
    pub(crate) fixpoint_ns: u128,
    pub(crate) fixpoint_iters: usize,
    pub(crate) total_fns: usize,
    pub(crate) cfgs_built: usize,
    pub(crate) liveness_runs: usize,
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static LAST_DOMAIN_TIMING: std::cell::Cell<DomainAnalysisTiming> =
        const { std::cell::Cell::new(DomainAnalysisTiming {
            total_ns: 0,
            cfg_build_ns: 0,
            fixpoint_ns: 0,
            fixpoint_iters: 0,
            total_fns: 0,
            cfgs_built: 0,
            liveness_runs: 0,
        }) };
}

fn fn_can_originate_domain_dep(
    fdecl: &FnDecl<'_>,
    profiles: &[ParamDomainProfile],
    items: &Items<'_>,
    types: &Types,
    ty_cache: &mut TyCarryCache,
) -> bool {
    if !fdecl.region_params.is_empty() {
        return true;
    }
    fdecl.params.iter().zip(profiles).any(|(p, prof)| {
        prof.may_carry_borrow()
            || !prof.scope_ptr_regions.is_empty()
            || ty_cache.may_carry_scope_ptr(p.ty, items, types)
    })
}

fn compute_fn_profiles(
    fdecl: &FnDecl<'_>,
    items: &Items<'_>,
    types: &Types,
) -> Vec<ParamDomainProfile> {
    let mut profiles = Vec::with_capacity(fdecl.params.len());
    for p in &fdecl.params {
        let mut prof = ParamDomainProfile::default();
        let mut seen = Vec::new();
        collect_param_domain_profile(p.ty, fdecl, items, types, None, None, &mut prof, &mut seen);
        profiles.push(prof);
    }
    profiles
}

impl ProgramDomainBorrowAnalysis {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compute(
        items: &Items<'_>,
        types: &Types,
        thir_fns: &[Option<std::rc::Rc<ThirFn>>],
        summaries: &[ModuleSuspendSummary],
        fn_uncond_susp: &[bool],
        cl_may_susp: &[Vec<bool>],
        target_pub_fns: &[usize],
    ) -> Self {
        Self::compute_with_seeded_summaries(
            items,
            types,
            thir_fns,
            summaries,
            fn_uncond_susp,
            cl_may_susp,
            target_pub_fns,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compute_with_seeded_summaries(
        items: &Items<'_>,
        types: &Types,
        thir_fns: &[Option<std::rc::Rc<ThirFn>>],
        summaries: &[ModuleSuspendSummary],
        fn_uncond_susp: &[bool],
        cl_may_susp: &[Vec<bool>],
        target_pub_fns: &[usize],
        seeded_fn_summaries: &[Option<BodyDomainSummary>],
    ) -> Self {
        #[cfg(test)]
        let t_total = std::time::Instant::now();
        let num_fns = items.fns.len();
        let mut ty_cache = TyCarryCache::default();
        let mut fn_profiles: Vec<Vec<ParamDomainProfile>> = vec![Vec::new(); num_fns];
        let mut profile_computed = vec![false; num_fns];
        let thir_has_body: Vec<bool> = thir_fns.iter().map(Option::is_some).collect();
        // Initialize `thir_present` from `thir_fns` and any verified incremental seeds up front
        // so skipped non-domain callees and reused callees resolve to their exact summary
        // rather than triggering the body-less conservative fallback.
        let thir_present: Vec<bool> = (0..num_fns)
            .map(|i| {
                thir_has_body[i]
                    || seeded_fn_summaries
                        .get(i)
                        .and_then(Option::as_ref)
                        .is_some()
            })
            .collect();
        let mut needed_fn = vec![false; num_fns];
        let mut reach_stack: Vec<usize> = Vec::new();

        #[cfg(test)]
        let t_cfg = std::time::Instant::now();

        // 1. Seed reachability ONLY from target-module public functions that can actually
        //    produce a non-empty `EffectiveDomainBorrowDep`.
        for &fi in target_pub_fns {
            if fi >= num_fns {
                continue;
            }
            if !profile_computed[fi] {
                fn_profiles[fi] = compute_fn_profiles(&items.fns[fi], items, types);
                profile_computed[fi] = true;
            }
            if thir_has_body[fi]
                && fn_can_originate_domain_dep(
                    &items.fns[fi],
                    &fn_profiles[fi],
                    items,
                    types,
                    &mut ty_cache,
                )
                && !needed_fn[fi]
            {
                needed_fn[fi] = true;
                reach_stack.push(fi);
            }
        }

        // Fast path: if NO target public function can originate any domain borrow dependency,
        // skip MiniCfg construction, liveness, and fixed-point propagation entirely.
        if reach_stack.is_empty() {
            #[cfg(test)]
            {
                let total_ns = t_total.elapsed().as_nanos();
                LAST_DOMAIN_TIMING.with(|cell| {
                    cell.set(DomainAnalysisTiming {
                        total_ns,
                        cfg_build_ns: t_cfg.elapsed().as_nanos(),
                        fixpoint_ns: 0,
                        fixpoint_iters: 0,
                        total_fns: num_fns,
                        cfgs_built: 0,
                        liveness_runs: 0,
                    });
                });
            }
            let mut fn_summaries = vec![BodyDomainSummary::default(); num_fns];
            for (fi, seed) in seeded_fn_summaries.iter().enumerate().take(num_fns) {
                if !thir_has_body[fi]
                    && let Some(s) = seed
                {
                    fn_summaries[fi] = s.clone();
                }
            }
            return Self {
                fn_profiles,
                fn_summaries,
                thir_present,
            };
        }

        // 2. Discover the exact reachable callee & closure-owner subgraph from eligible roots.
        let mut needed_order: Vec<usize> = Vec::new();
        let mut callees_scratch: Vec<usize> = Vec::new();
        let mut cl_owners_scratch: Vec<usize> = Vec::new();
        while let Some(fi) = reach_stack.pop() {
            needed_order.push(fi);
            let Some(tf) = &thir_fns[fi] else {
                continue;
            };
            callees_scratch.clear();
            cl_owners_scratch.clear();
            collect_thir_call_deps(
                &tf.body,
                types,
                &mut callees_scratch,
                &mut cl_owners_scratch,
            );
            for cl in &tf.closures {
                collect_thir_call_deps(
                    &cl.body,
                    types,
                    &mut callees_scratch,
                    &mut cl_owners_scratch,
                );
            }
            for &callee in &callees_scratch {
                if callee >= num_fns || needed_fn[callee] || !thir_has_body[callee] {
                    continue;
                }
                if !profile_computed[callee] {
                    fn_profiles[callee] = compute_fn_profiles(&items.fns[callee], items, types);
                    profile_computed[callee] = true;
                }
                if fn_can_originate_domain_dep(
                    &items.fns[callee],
                    &fn_profiles[callee],
                    items,
                    types,
                    &mut ty_cache,
                ) {
                    needed_fn[callee] = true;
                    reach_stack.push(callee);
                }
            }
            for &owner in &cl_owners_scratch {
                if owner >= num_fns || needed_fn[owner] || !thir_has_body[owner] {
                    continue;
                }
                if !profile_computed[owner] {
                    fn_profiles[owner] = compute_fn_profiles(&items.fns[owner], items, types);
                    profile_computed[owner] = true;
                }
                needed_fn[owner] = true;
                reach_stack.push(owner);
            }
        }

        // 3. Build MiniCFGs ONLY for functions in `needed_order` (and their closures).
        let mut fn_cfgs: Vec<Option<(MiniCfg, Vec<SlotOrigin>)>> =
            (0..num_fns).map(|_| None).collect();
        let mut cl_cfgs: Vec<Vec<(MiniCfg, Vec<SlotOrigin>)>> =
            (0..num_fns).map(|_| Vec::new()).collect();
        #[cfg(test)]
        let mut cfgs_built = 0usize;
        #[cfg(test)]
        let mut liveness_runs = 0usize;

        for &fi in &needed_order {
            let Some(tf) = &thir_fns[fi] else {
                continue;
            };
            let fdecl = &items.fns[fi];
            let profiles = &fn_profiles[fi];
            let local_tys: Vec<Ty> = tf.locals.iter().map(|l| l.ty).collect();
            let cfg = MiniCfgBuilder::build(
                fi,
                items,
                types,
                &mut ty_cache,
                summaries,
                fn_uncond_susp,
                cl_may_susp,
                &local_tys,
                &[],
                &tf.body,
            );
            #[cfg(test)]
            {
                cfgs_built += 1;
                if cfg.has_suspend_call {
                    liveness_runs += 1;
                }
            }
            let mut init = vec![SlotOrigin::default(); cfg.num_slots];
            for (pidx, (&lid, prof)) in tf.params.iter().zip(profiles).enumerate() {
                let slot = lid.0 as usize;
                if slot < init.len() {
                    for &r in &prof.scope_ptr_regions {
                        init[slot].insert_ptr_region(r);
                    }
                    let pty = local_tys[slot];
                    if !prof.scope_ptr_regions.is_empty()
                        || ty_cache.may_carry_scope_ptr(pty, items, types)
                    {
                        init[slot].insert_ptr_param(pidx);
                    }
                    for &r in &prof.direct_borrow_regions {
                        init[slot].insert_borrow_region(r);
                    }
                    if prof.may_carry_borrow() {
                        init[slot].insert_borrow_param(pidx);
                    }
                }
            }
            fn_cfgs[fi] = Some((cfg, init));

            let mut closures_for_fn = Vec::with_capacity(tf.closures.len());
            for cl in &tf.closures {
                let cl_local_tys: Vec<Ty> = cl.locals.iter().map(|l| l.ty).collect();
                let cl_cfg = MiniCfgBuilder::build(
                    fi,
                    items,
                    types,
                    &mut ty_cache,
                    summaries,
                    fn_uncond_susp,
                    cl_may_susp,
                    &cl_local_tys,
                    &cl.capture_tys,
                    &cl.body,
                );
                #[cfg(test)]
                {
                    cfgs_built += 1;
                    if cl_cfg.has_suspend_call {
                        liveness_runs += 1;
                    }
                }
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
                        for &r in &prof.scope_ptr_regions {
                            cl_init[slot].insert_ptr_region(r);
                        }
                        if !prof.scope_ptr_regions.is_empty()
                            || ty_cache.may_carry_scope_ptr(pty, items, types)
                        {
                            cl_init[slot].insert_ptr_param(pidx);
                        }
                        for &r in &prof.direct_borrow_regions {
                            cl_init[slot].insert_borrow_region(r);
                        }
                        if prof.may_carry_borrow() {
                            cl_init[slot].insert_borrow_param(pidx);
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
                        for &r in &prof.scope_ptr_regions {
                            cl_init[slot].insert_ptr_region(r);
                        }
                        if !prof.scope_ptr_regions.is_empty()
                            || ty_cache.may_carry_scope_ptr(cty, items, types)
                        {
                            cl_init[slot].insert_ptr_capture(ci);
                        }
                        for &r in &prof.direct_borrow_regions {
                            cl_init[slot].insert_borrow_region(r);
                        }
                        if prof.may_carry_borrow() {
                            cl_init[slot].insert_borrow_capture(ci);
                        }
                    }
                }
                closures_for_fn.push((cl_cfg, cl_init));
            }
            cl_cfgs[fi] = closures_for_fn;
        }
        #[cfg(test)]
        let cfg_build_ns = t_cfg.elapsed().as_nanos();

        // 4. Build reverse dependency edges for demand-driven interprocedural worklist.
        let mut fn_dependents: Vec<Vec<BodyNode>> = vec![Vec::new(); num_fns];
        let mut cl_dependents: HashMap<(usize, usize), Vec<BodyNode>> = HashMap::new();
        let mut cap_dependents: HashMap<(usize, usize), Vec<BodyNode>> = HashMap::new();

        let register_cfg_deps =
            |node: BodyNode,
             cfg: &MiniCfg,
             fn_deps: &mut [Vec<BodyNode>],
             cl_deps: &mut HashMap<(usize, usize), Vec<BodyNode>>,
             cap_deps: &mut HashMap<(usize, usize), Vec<BodyNode>>| {
                for bb in &cfg.blocks {
                    for op in &bb.ops {
                        if let MiniOp::Call { kind, .. } = op {
                            match kind {
                                MiniCallKind::Direct {
                                    callee,
                                    invoked_closure_args,
                                } => {
                                    let cidx = callee.0 as usize;
                                    if cidx < fn_deps.len() {
                                        fn_deps[cidx].push(node);
                                    }
                                    for &cid in invoked_closure_args {
                                        cl_deps.entry(cid).or_default().push(node);
                                        cap_deps.entry(cid).or_default().push(node);
                                    }
                                }
                                MiniCallKind::Closure { owner, id, .. } => {
                                    cl_deps.entry((*owner, *id)).or_default().push(node);
                                    cap_deps.entry((*owner, *id)).or_default().push(node);
                                }
                                MiniCallKind::GoSpawn { owner, id, .. } => {
                                    cl_deps.entry((*owner, *id)).or_default().push(node);
                                }
                                MiniCallKind::UnknownCallable { .. } | MiniCallKind::SuspendOp => {}
                            }
                        }
                    }
                }
            };

        for &fi in &needed_order {
            if let Some((cfg, _)) = &fn_cfgs[fi] {
                register_cfg_deps(
                    BodyNode::Fn(fi),
                    cfg,
                    &mut fn_dependents,
                    &mut cl_dependents,
                    &mut cap_dependents,
                );
            }
            for (ci, (cl_cfg, _)) in cl_cfgs[fi].iter().enumerate() {
                register_cfg_deps(
                    BodyNode::Closure(fi, ci),
                    cl_cfg,
                    &mut fn_dependents,
                    &mut cl_dependents,
                    &mut cap_dependents,
                );
            }
        }

        let mut fn_summaries = vec![BodyDomainSummary::default(); num_fns];
        for (fi, seed) in seeded_fn_summaries.iter().enumerate().take(num_fns) {
            if !thir_has_body[fi]
                && let Some(s) = seed
            {
                fn_summaries[fi] = s.clone();
            }
        }
        let mut cl_summaries: Vec<Vec<BodyDomainSummary>> = cl_cfgs
            .iter()
            .map(|cs| vec![BodyDomainSummary::default(); cs.len()])
            .collect();
        let mut fn_closure_caps: HashMap<(usize, usize), Vec<SlotOrigin>> = HashMap::new();

        // 5. Demand-driven monotone interprocedural worklist fixed-point.
        //    Seed in reverse discovery order (callees / closures first) so most bodies converge
        //    in a single pass.
        #[cfg(test)]
        let t_fp = std::time::Instant::now();
        #[cfg(test)]
        let mut fixpoint_evals = 0usize;

        let mut worklist: std::collections::VecDeque<BodyNode> = std::collections::VecDeque::new();
        let mut in_fn_queue = vec![false; num_fns];
        let mut in_cl_queue: Vec<Vec<bool>> =
            cl_cfgs.iter().map(|cs| vec![false; cs.len()]).collect();

        for &fi in needed_order.iter().rev() {
            for (ci, queued) in in_cl_queue[fi].iter_mut().enumerate() {
                *queued = true;
                worklist.push_back(BodyNode::Closure(fi, ci));
            }
            if fn_cfgs[fi].is_some() {
                in_fn_queue[fi] = true;
                worklist.push_back(BodyNode::Fn(fi));
            }
        }

        let enqueue = |node: BodyNode,
                       worklist: &mut std::collections::VecDeque<BodyNode>,
                       in_fn_q: &mut [bool],
                       in_cl_q: &mut [Vec<bool>]| match node {
            BodyNode::Fn(f) => {
                if f < in_fn_q.len() && !in_fn_q[f] {
                    in_fn_q[f] = true;
                    worklist.push_back(BodyNode::Fn(f));
                }
            }
            BodyNode::Closure(o, c) => {
                if o < in_cl_q.len() && c < in_cl_q[o].len() && !in_cl_q[o][c] {
                    in_cl_q[o][c] = true;
                    worklist.push_back(BodyNode::Closure(o, c));
                }
            }
        };

        let mut caps_grew: Vec<(usize, usize)> = Vec::new();
        while let Some(node) = worklist.pop_front() {
            caps_grew.clear();
            #[cfg(test)]
            {
                fixpoint_evals += 1;
            }
            match node {
                BodyNode::Fn(fi) => {
                    in_fn_queue[fi] = false;
                    if let Some((cfg, init)) = &fn_cfgs[fi] {
                        let next = analyze_cfg(
                            cfg,
                            init,
                            &fn_summaries,
                            &cl_summaries,
                            &thir_present,
                            &mut fn_closure_caps,
                            &mut caps_grew,
                        );
                        if fn_summaries[fi] != next {
                            fn_summaries[fi] = next;
                            for &dep in &fn_dependents[fi] {
                                enqueue(dep, &mut worklist, &mut in_fn_queue, &mut in_cl_queue);
                            }
                        }
                    }
                }
                BodyNode::Closure(fi, ci) => {
                    in_cl_queue[fi][ci] = false;
                    let (cfg, init) = &cl_cfgs[fi][ci];
                    let next = analyze_cfg(
                        cfg,
                        init,
                        &fn_summaries,
                        &cl_summaries,
                        &thir_present,
                        &mut fn_closure_caps,
                        &mut caps_grew,
                    );
                    if cl_summaries[fi][ci] != next {
                        cl_summaries[fi][ci] = next;
                        if let Some(deps) = cl_dependents.get(&(fi, ci)) {
                            for &dep in deps {
                                enqueue(dep, &mut worklist, &mut in_fn_queue, &mut in_cl_queue);
                            }
                        }
                    }
                }
            }
            for &cid in &caps_grew {
                if let Some(deps) = cap_dependents.get(&cid) {
                    for &dep in deps {
                        enqueue(dep, &mut worklist, &mut in_fn_queue, &mut in_cl_queue);
                    }
                }
            }
        }

        #[cfg(test)]
        {
            let fixpoint_ns = t_fp.elapsed().as_nanos();
            let total_ns = t_total.elapsed().as_nanos();
            LAST_DOMAIN_TIMING.with(|cell| {
                cell.set(DomainAnalysisTiming {
                    total_ns,
                    cfg_build_ns,
                    fixpoint_ns,
                    fixpoint_iters: fixpoint_evals,
                    total_fns: num_fns,
                    cfgs_built,
                    liveness_runs,
                });
            });
        }

        Self {
            fn_profiles,
            fn_summaries,
            thir_present,
        }
    }

    pub(crate) fn summary_for_fn(&self, fidx: usize) -> Option<BodyDomainSummary> {
        self.thir_present
            .get(fidx)
            .copied()
            .unwrap_or(false)
            .then(|| self.fn_summaries[fidx].clone())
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
        summary.pinned_regions.for_each(|region| {
            out.push(EffectiveDomainBorrowDep::DomainParam {
                region: region as u32,
            });
        });
        summary.pinned_params.for_each(|pidx| {
            if let Some(prof) = profiles.get(pidx) {
                emit_param_deps(pidx, prof, &mut out);
            }
        });
        if result_is_opaque {
            let mut ret_params = summary.returned_params.clone();
            ret_params.union_with(&summary.returned_borrow_from_ptr_params);
            ret_params.for_each(|pidx| {
                out.push(EffectiveDomainBorrowDep::OpaqueReturn {
                    from_param: Some(pidx),
                });
            });
            if !summary.returned_regions.is_empty() && ret_params.is_empty() {
                out.push(EffectiveDomainBorrowDep::OpaqueReturn { from_param: None });
            }
        } else if result_may_carry_borrow {
            summary.returned_params.for_each(|pidx| {
                out.push(EffectiveDomainBorrowDep::ResultPayload { param_index: pidx });
            });
            summary.returned_borrow_from_ptr_params.for_each(|pidx| {
                out.push(EffectiveDomainBorrowDep::ResultPayload { param_index: pidx });
            });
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
