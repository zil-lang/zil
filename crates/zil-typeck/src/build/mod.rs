//! mono + build: instantiate generic functions on demand and lower THIR to
//! body IR.
//!
//! The builder follows the rustc MIR builder: an expression is lowered as a
//! place, an operand, an rvalue, or "into" a destination place. User
//! bindings get `StorageLive`/`StorageDead` at their lexical scope;
//! compiler temporaries carry no storage markers (their liveness is derived
//! from uses by the kernel). Matches are compiled to decision trees whose
//! exhaustive tag switches send the remaining edge to `Unreachable`; the
//! kernel proves that edge infeasible.

use crate::infer::resolve_closure_for_suspend;
use crate::items::{FnRoleSpec, Items};
use crate::literal;
use crate::thir::*;
use crate::ty::{AdtRef, ClosureRef, OpaqueKind, ScopeAddrSpec, TraitRef, Ty, TyData, Types};
use crate::{ConstEvaluator, CtValue, diag};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use zil_base::{Diagnostic, NodeId, Span};
use zil_ir::body::{
    AdtDef, AdtId, AdtKind, AggregateKind, ArgsId, Block, BlockId, Body, Callee, ClosureDef,
    ClosureId, ConstValue, DynDef, DynId, DynImpl, DynSlotSig, FieldDef, FieldIdx, FieldRef,
    FloatTy, FnId, FnRole, FnSig, ForeignAbi, ForeignDecl, ForeignId, Function, FunctionSourceMap,
    GenericArgs, Instruction, InstructionKind, IntTy, IntrinsicOp, Local, LocalDecl, Module,
    Mutability, OpLocation, OpaqueTy, Operand, ParamEnv, Place, Projection, Region, ResumeMode,
    Rvalue, ScopeAddr, SourceMap, SourceRelation, StaticId, Terminator, TyId, TyKind, ValueClass,
    VariantDef, VariantIdx,
};

mod builder;
mod expr;
mod naming;

pub use naming::eval_ct_type_expr;
use naming::*;
pub(crate) use naming::{format_canonical_ty_label, format_mono_args_tag};

pub(super) enum UnionLowered {
    Single(TyId),
    Adt {
        adt: AdtId,
        args: ArgsId,
        member_tys: Vec<TyId>,
    },
}

pub(crate) fn canonicalize_scope_addrs(addrs: &[ScopeAddr]) -> Vec<ScopeAddr> {
    if addrs.iter().all(|&a| a == ScopeAddr::Native) {
        Vec::new()
    } else {
        addrs.to_vec()
    }
}

pub(crate) fn resolve_scope_addr_spec(spec: ScopeAddrSpec, env: &[ScopeAddr]) -> ScopeAddr {
    match spec {
        ScopeAddrSpec::Concrete(a) => a,
        ScopeAddrSpec::Param(r) => env.get(r as usize).copied().unwrap_or(ScopeAddr::Native),
        ScopeAddrSpec::Var(_) => ScopeAddr::Native,
    }
}

fn format_scope_addr_tag(addrs: &[ScopeAddr]) -> String {
    if addrs.is_empty() || addrs.iter().all(|&a| a == ScopeAddr::Native) {
        return String::new();
    }
    let parts: Vec<&str> = addrs
        .iter()
        .map(|a| match a {
            ScopeAddr::Native => "nat",
            ScopeAddr::U32 => "u32",
            ScopeAddr::U16 => "u16",
        })
        .collect();
    format!("$sa_{}", parts.join("_"))
}

/// Canonicalizes a scope-parameter aliasing partition in deterministic
/// first-occurrence order (`[0, 1, 2, ...]`).
///
/// Returns an empty vector when all scope parameters are pairwise distinct
/// (the common identity partition `[0, 1, ..., n-1]`), and a non-empty
/// canonical partition (e.g. `[0, 0]`, `[0, 1, 0]`) whenever two or more
/// scope parameters alias the same runtime scope.
pub(crate) fn canonicalize_scope_eq(eq: &[u32]) -> Vec<u32> {
    if eq.len() <= 1 {
        return Vec::new();
    }
    let mut seen: Vec<u32> = Vec::with_capacity(eq.len());
    let mut out: Vec<u32> = Vec::with_capacity(eq.len());
    for &c in eq {
        if let Some(pos) = seen.iter().position(|&x| x == c) {
            out.push(pos as u32);
        } else {
            let id = seen.len() as u32;
            seen.push(c);
            out.push(id);
        }
    }
    if out.iter().enumerate().all(|(i, &c)| c == i as u32) {
        Vec::new()
    } else {
        out
    }
}

fn format_scope_eq_tag(eq: &[u32]) -> String {
    if eq.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = eq.iter().map(|c| c.to_string()).collect();
    format!("$seq_{}", parts.join("_"))
}

/// Canonical monomorphization sharing equivalence key for a function instance.
///
/// Two instantiations share one compiled body if and only if they have the same:
/// - declaration (`fn_ref`),
/// - region-alpha-canonicalized type/const arguments (`args`),
/// - scope addressing modes (`scope_addrs`: `Native` vs `U32` vs `U16`),
/// - scope aliasing equivalence partition (`scope_eq`: e.g. `(@s1, @s2)` vs `(@s1, @s1)`).
///
/// `unshared_tag` is always `None` when `Limits::share_generics` is enabled (default).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MonoFnKey {
    pub(crate) fn_ref: FnRef,
    pub(crate) args: Vec<Ty>,
    pub(crate) scope_addrs: Vec<ScopeAddr>,
    pub(crate) scope_eq: Vec<u32>,
    pub(crate) unshared_tag: Option<u64>,
}

/// Canonical monomorphization key for a closure instance, preserving its enclosing
/// owner's scope addressing modes (`scope_addrs`) and scope aliasing partition
/// (`scope_eq`) so closures never conflate `Native`/`U32`/`U16` captures or
/// aliased vs distinct scope partitions.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MonoClosureKey {
    pub(crate) owner: FnRef,
    pub(crate) args: Vec<Ty>,
    pub(crate) scope_addrs: Vec<ScopeAddr>,
    pub(crate) scope_eq: Vec<u32>,
    pub(crate) cid: ClosureRef,
}

/// Canonicalizes a function instantiation identity using the single shared
/// monomorphization sharing policy (used by both `build::Mono` and `semantic_index`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn canonicalize_mono_fn_key(
    items: &Items<'_>,
    types: &mut Types,
    limits: Limits,
    f: FnRef,
    args: Vec<Ty>,
    scope_addrs: &[ScopeAddr],
    scope_eq: &[u32],
    caller_scope_eq: &[u32],
    seeded_region_map: &[(u32, u32)],
    unshared_tag: Option<u64>,
) -> MonoFnKey {
    let decl_region_count = items.func(f).region_params.len() as u32;
    let canon_args = if limits.share_generics && !args.is_empty() {
        types.canonicalize_regions_for_sharing(
            &args,
            decl_region_count,
            caller_scope_eq,
            seeded_region_map,
        )
    } else {
        args
    };
    let canon_addrs = canonicalize_scope_addrs(scope_addrs);
    let canon_eq = canonicalize_scope_eq(scope_eq);
    let effective_unshared = if limits.share_generics {
        None
    } else {
        unshared_tag
    };
    MonoFnKey {
        fn_ref: f,
        args: canon_args,
        scope_addrs: canon_addrs,
        scope_eq: canon_eq,
        unshared_tag: effective_unshared,
    }
}

/// Canonicalizes a closure instantiation identity using the single shared
/// monomorphization sharing policy (used by both `build::Mono` and `semantic_index`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn canonicalize_mono_closure_key(
    items: &Items<'_>,
    types: &mut Types,
    limits: Limits,
    owner: FnRef,
    args: Vec<Ty>,
    scope_addrs: &[ScopeAddr],
    scope_eq: &[u32],
    cid: ClosureRef,
) -> MonoClosureKey {
    let owner_region_count = items.func(owner).region_params.len() as u32;
    let canon_addrs = canonicalize_scope_addrs(scope_addrs);
    let canon_eq = canonicalize_scope_eq(scope_eq);
    let canon_args = if limits.share_generics && !args.is_empty() {
        types.canonicalize_regions_for_sharing(&args, owner_region_count, &canon_eq, &[])
    } else {
        args
    };
    MonoClosureKey {
        owner,
        args: canon_args,
        scope_addrs: canon_addrs,
        scope_eq: canon_eq,
        cid,
    }
}

/// Substitutes type arguments, scope addressing modes, and closure owner scope
/// context into `ty` and normalizes associated projections (mirrors `Builder::closed`
/// without requiring opaque-return MIR lowering).
#[cfg(feature = "ide")]
pub(crate) fn close_ty_in_scope_ctx(
    items: &Items<'_>,
    types: &mut Types,
    ty: Ty,
    owner_fn: FnRef,
    subst: &[Ty],
    scope_addrs: &[ScopeAddr],
    scope_eq: &[u32],
) -> Ty {
    let mut t = if subst.is_empty() {
        ty
    } else {
        types.subst(ty, subst)
    };
    let owner_regions = items.func(owner_fn).region_params.len();
    let addr_len = owner_regions.max(scope_addrs.len());
    if addr_len > 0 {
        let specs: Vec<ScopeAddrSpec> = (0..addr_len)
            .map(|i| {
                ScopeAddrSpec::Concrete(scope_addrs.get(i).copied().unwrap_or(ScopeAddr::Native))
            })
            .collect();
        t = types.subst_scope_addrs(t, &specs);
    }
    if !scope_addrs.is_empty() || !scope_eq.is_empty() {
        t = types.bind_closure_owner_scope_ctx(t, owner_fn, scope_addrs, scope_eq);
    }
    items.normalize_ty(t, types)
}

/// Resolved call-site scope addressing, aliasing partition, seeded region mapping,
/// and unshared tag for calling `callee` from `owner_fn`.
pub(crate) struct ResolvedCallScope {
    pub(crate) closed_scope_addrs: Vec<ScopeAddr>,
    pub(crate) callee_scope_eq: Vec<u32>,
    pub(crate) seeded_region_map: Vec<(u32, u32)>,
    pub(crate) unshared_tag: Option<u64>,
}

/// Single shared call-site scope-argument, addressing, and aliasing-partition
/// resolver used by both `build::expr` lowering and `semantic_index` budget checking.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_call_scope_context(
    items: &Items<'_>,
    types: &mut Types,
    limits: Limits,
    owner_fn: FnRef,
    caller_scope_addrs: &[ScopeAddr],
    caller_scope_eq: &[u32],
    callee: FnRef,
    closed_type_args: &[Ty],
    closed_arg_tys: &[Ty],
    call_scope_addrs: &[ScopeAddrSpec],
    call_scope_args: &[(u32, ScopeTarget)],
    scope_alias_unknown: &[u32],
) -> ResolvedCallScope {
    let closed_scope_addrs: Vec<ScopeAddr> = call_scope_addrs
        .iter()
        .map(|&s| resolve_scope_addr_spec(s, caller_scope_addrs))
        .collect();
    let decl = items.func(callee);
    let callee_regions = decl.region_params.len() as u32;
    let mut callee_scope_eq = Vec::new();
    let mut seeded_region_map: Vec<(u32, u32)> = Vec::new();
    let mut unshared_tag: Option<u64> = None;

    if callee_regions > 0 {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum CallScopeOrigin {
            LocalArena(LocalId),
            StructLocal(LocalId),
            ParamClass(u32),
            /// Scope provenance could not be statically proven to be a specific
            /// concrete arena or caller scope parameter; conservatively treated
            /// as potentially aliasing every other scope parameter of the same
            /// addressing representation.
            Unknown,
        }

        let callee_param_tys: Vec<Ty> = decl.params.iter().map(|p| p.ty).collect();
        let mut region_bindings: Vec<Option<Option<u32>>> = vec![None; callee_regions as usize];
        let addr_specs: Vec<ScopeAddrSpec> = closed_scope_addrs
            .iter()
            .map(|&a| ScopeAddrSpec::Concrete(a))
            .collect();
        for (&p_ty, &a_ty) in callee_param_tys.iter().zip(closed_arg_tys) {
            let mut p_sub = types.subst(p_ty, closed_type_args);
            if !addr_specs.is_empty() {
                p_sub = types.subst_scope_addrs(p_sub, &addr_specs);
            }
            types.collect_region_bindings(p_sub, a_ty, &mut region_bindings);
        }
        for (g, &ta) in decl.generics.iter().zip(closed_type_args.iter()) {
            let Some((_, wp, wr)) = &g.callable else {
                continue;
            };
            let concrete = items.normalize_ty(ta, types);
            let concrete_sig = match types.data(types.shallow(concrete)).clone() {
                TyData::Closure { params, result, .. }
                | TyData::ImplCallable { params, result, .. }
                | TyData::FnPtr { params, result, .. }
                | TyData::DynCallable { params, result, .. } => Some((params, result)),
                TyData::Unit
                | TyData::Bool
                | TyData::Never
                | TyData::Int(_)
                | TyData::Float(_)
                | TyData::Adt { .. }
                | TyData::Tuple(_)
                | TyData::Union { .. }
                | TyData::Array { .. }
                | TyData::Slice(_)
                | TyData::Ref { .. }
                | TyData::ScopePtr { .. }
                | TyData::RawPtr { .. }
                | TyData::Opaque(_)
                | TyData::ErrorUnion { .. }
                | TyData::OpaqueReturn { .. }
                | TyData::Dyn { .. }
                | TyData::BoxDyn { .. }
                | TyData::Param(_)
                | TyData::SelfParam
                | TyData::Assoc { .. }
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => None,
            };
            if let Some((gp, gr)) = concrete_sig {
                for (&wp_ty, &gp_ty) in wp.iter().zip(gp.iter()) {
                    let mut wp_sub = types.subst(wp_ty, closed_type_args);
                    if !addr_specs.is_empty() {
                        wp_sub = types.subst_scope_addrs(wp_sub, &addr_specs);
                    }
                    types.collect_region_bindings(wp_sub, gp_ty, &mut region_bindings);
                }
                let mut wr_sub = types.subst(*wr, closed_type_args);
                if !addr_specs.is_empty() {
                    wr_sub = types.subst_scope_addrs(wr_sub, &addr_specs);
                }
                types.collect_region_bindings(wr_sub, gr, &mut region_bindings);
            }
        }

        let mut origins: Vec<CallScopeOrigin> = Vec::with_capacity(callee_regions as usize);
        let mut origin_addrs: Vec<ScopeAddr> = Vec::with_capacity(callee_regions as usize);
        for r_idx in 0..callee_regions {
            let addr = closed_scope_addrs
                .get(r_idx as usize)
                .copied()
                .unwrap_or(ScopeAddr::Native);
            let origin = if scope_alias_unknown.contains(&r_idx) {
                // Whole-function conservative alias analysis marked this scope
                // parameter uncertain: force conservative `$seq_...` aliasing
                // without disturbing the flow-sensitive compact arena base.
                CallScopeOrigin::Unknown
            } else if let Some(&(_, target)) = call_scope_args.iter().find(|(r, _)| *r == r_idx) {
                match target {
                    ScopeTarget::LocalArena(lid) => CallScopeOrigin::LocalArena(lid),
                    ScopeTarget::StructLocal { local, .. } => CallScopeOrigin::StructLocal(local),
                    ScopeTarget::ParamArena(caller_r) => {
                        let rep = caller_scope_eq
                            .get(caller_r as usize)
                            .copied()
                            .unwrap_or(caller_r);
                        CallScopeOrigin::ParamClass(rep)
                    }
                }
            } else if let Some(caller_r) = region_bindings
                .get(r_idx as usize)
                .copied()
                .flatten()
                .flatten()
            {
                let rep = caller_scope_eq
                    .get(caller_r as usize)
                    .copied()
                    .unwrap_or(caller_r);
                CallScopeOrigin::ParamClass(rep)
            } else {
                // Never compare local variable IDs or guess `Distinct`:
                // unknown scope provenance must conservatively assume aliasing.
                CallScopeOrigin::Unknown
            };
            if let CallScopeOrigin::ParamClass(caller_rep) = origin
                && !seeded_region_map.iter().any(|&(src, _)| src == caller_rep)
            {
                seeded_region_map.push((caller_rep, r_idx));
            }
            origins.push(origin);
            origin_addrs.push(addr);
        }

        if callee_regions >= 2 {
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum EffectiveOrigin {
                Known(CallScopeOrigin, ScopeAddr),
                ConservativeAliased(ScopeAddr),
            }
            let mut unknown_native = false;
            let mut unknown_u32 = false;
            let mut unknown_u16 = false;
            for (&orig, &addr) in origins.iter().zip(&origin_addrs) {
                if orig == CallScopeOrigin::Unknown {
                    match addr {
                        ScopeAddr::Native => unknown_native = true,
                        ScopeAddr::U32 => unknown_u32 = true,
                        ScopeAddr::U16 => unknown_u16 = true,
                    }
                }
            }
            let effective: Vec<EffectiveOrigin> = origins
                .iter()
                .zip(&origin_addrs)
                .map(|(&orig, &addr)| {
                    let has_unknown = match addr {
                        ScopeAddr::Native => unknown_native,
                        ScopeAddr::U32 => unknown_u32,
                        ScopeAddr::U16 => unknown_u16,
                    };
                    if has_unknown {
                        EffectiveOrigin::ConservativeAliased(addr)
                    } else {
                        EffectiveOrigin::Known(orig, addr)
                    }
                })
                .collect();
            callee_scope_eq = effective
                .iter()
                .map(|o| {
                    effective
                        .iter()
                        .position(|x| x == o)
                        .expect("effective origin present") as u32
                })
                .collect();
        }

        if !limits.share_generics {
            // Deterministic FNV-1a 64-bit tag of caller + concrete scope origins
            // to simulate per-scope unshared monomorphization in unit checks.
            let mut h: u64 = 0xcbf29ce484222325;
            let mut mix = |v: u64| {
                h ^= v;
                h = h.wrapping_mul(0x100000001b3);
            };
            mix(u64::from(owner_fn.0));
            for (idx, &o) in origins.iter().enumerate() {
                match o {
                    CallScopeOrigin::LocalArena(lid) => {
                        mix(1);
                        mix(u64::from(lid.0));
                    }
                    CallScopeOrigin::StructLocal(lid) => {
                        mix(2);
                        mix(u64::from(lid.0));
                    }
                    CallScopeOrigin::ParamClass(c) => {
                        mix(3);
                        mix(u64::from(c));
                    }
                    CallScopeOrigin::Unknown => {
                        mix(4);
                        mix(idx as u64);
                    }
                }
            }
            unshared_tag = Some(h);
        }
    }

    ResolvedCallScope {
        closed_scope_addrs,
        callee_scope_eq,
        seeded_region_map,
        unshared_tag,
    }
}

/// Work limits of one lowering request.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub instances: usize,
    /// Enable safe domain-erased generic code sharing across layout-equivalent scopes
    /// (default `true`; disabling is intended only for A/B compile/size benchmarking).
    pub share_generics: bool,
    /// Resolved compilation target driving target-dependent integer widths, layout,
    /// and Body IR target headers.
    pub target: zil_base::ResolvedTarget,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            instances: 4096,
            share_generics: true,
            target: zil_base::ResolvedTarget::LinuxX64,
        }
    }
}

/// Computes the minimum `FnSig.region_params` count needed to declare every
/// `Region::Param(idx)` appearing in `params` or `result` (which can arise when
/// a generic function is monomorphized with reference-bearing type arguments).
fn max_region_param_count(tys: &zil_ir::body::TyTable, params: &[TyId], result: TyId) -> u32 {
    fn walk_region(r: Region, out: &mut u32) {
        if let Region::Param(idx) = r {
            *out = (*out).max(idx + 1);
        }
    }
    fn walk_ty(tys: &zil_ir::body::TyTable, ty: TyId, visited: &mut HashSet<TyId>, out: &mut u32) {
        if !visited.insert(ty) {
            return;
        }
        match tys.kind(ty) {
            TyKind::Ref {
                region, pointee, ..
            }
            | TyKind::ScopePtr {
                region, pointee, ..
            } => {
                walk_region(*region, out);
                walk_ty(tys, *pointee, visited, out);
            }
            TyKind::RawPtr { pointee, .. } => {
                walk_ty(tys, *pointee, visited, out);
            }
            TyKind::Tuple(elems) => {
                for &e in elems {
                    walk_ty(tys, e, visited, out);
                }
            }
            TyKind::Array { element, .. } | TyKind::Slice(element) => {
                walk_ty(tys, *element, visited, out);
            }
            TyKind::Adt { args, .. } => {
                let a = tys.args(*args);
                for &r in &a.regions {
                    walk_region(r, out);
                }
                for &t in &a.tys {
                    walk_ty(tys, t, visited, out);
                }
            }
            TyKind::FnPtr { params, result } => {
                for &p in params {
                    walk_ty(tys, p, visited, out);
                }
                walk_ty(tys, *result, visited, out);
            }
            TyKind::Closure { def, args } => {
                let a = tys.args(*args);
                for &r in &a.regions {
                    walk_region(r, out);
                }
                for &t in &a.tys {
                    walk_ty(tys, t, visited, out);
                }
                if let Some(cdef) = tys.closure(*def) {
                    for &c in &cdef.captures {
                        walk_ty(tys, c, visited, out);
                    }
                    for &p in &cdef.params {
                        walk_ty(tys, p, visited, out);
                    }
                    walk_ty(tys, cdef.result, visited, out);
                }
            }
            TyKind::ErrorUnion { ok, err } => {
                walk_ty(tys, *ok, visited, out);
                walk_ty(tys, *err, visited, out);
            }
            TyKind::Dyn { regions, .. } => {
                for r in regions {
                    if let Region::Param(i) = r {
                        *out = (*out).max(*i + 1);
                    }
                }
            }
            TyKind::BoxDyn {
                regions, context, ..
            } => {
                for r in regions {
                    if let Region::Param(i) = r {
                        *out = (*out).max(*i + 1);
                    }
                }
                if let Some(c) = context {
                    walk_ty(tys, *c, visited, out);
                }
            }
            TyKind::Opaque(
                OpaqueTy::Pool { element }
                | OpaqueTy::Vec { element }
                | OpaqueTy::VecIntoIter { element }
                | OpaqueTy::Cell { inner: element }
                | OpaqueTy::Mutex { payload: element },
            ) => {
                walk_ty(tys, *element, visited, out);
            }
            TyKind::Opaque(OpaqueTy::PoolKey { region })
            | TyKind::Opaque(OpaqueTy::AsyncTaskScope { region }) => {
                walk_region(*region, out);
            }
            TyKind::Opaque(
                OpaqueTy::AsyncTask { region, result }
                | OpaqueTy::AsyncTaskReservation { region, result }
                | OpaqueTy::MutexGuard {
                    region,
                    payload: result,
                },
            ) => {
                walk_region(*region, out);
                walk_ty(tys, *result, visited, out);
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Never
            | TyKind::Param(_)
            | TyKind::Opaque(_) => {}
        }
    }
    let mut visited = HashSet::new();
    let mut out = 0u32;
    for &p in params {
        walk_ty(tys, p, &mut visited, &mut out);
    }
    walk_ty(tys, result, &mut visited, &mut out);
    out
}

pub(super) enum ThirStore<'c> {
    ReadOnly(&'c [Option<Rc<ThirFn>>]),
    Mutable(&'c mut [Option<Rc<ThirFn>>]),
}

impl<'c> ThirStore<'c> {
    pub(super) fn as_slice(&self) -> &[Option<Rc<ThirFn>>] {
        match self {
            Self::ReadOnly(s) => s,
            Self::Mutable(s) => s,
        }
    }

    pub(super) fn reborrow(&mut self) -> ThirStore<'_> {
        match self {
            Self::ReadOnly(s) => ThirStore::ReadOnly(s),
            Self::Mutable(s) => ThirStore::Mutable(s),
        }
    }
}

pub struct Mono<'c, 'a, 'e> {
    pub(crate) items: &'c Items<'a>,
    types: &'c mut Types,
    thir: ThirStore<'c>,
    diags: &'c mut Vec<Diagnostic>,
    limits: Limits,
    ct: Option<&'e mut dyn ConstEvaluator>,
    is_ct_eval: bool,
    pub module: Module,
    pub source_map: SourceMap,
    instances: HashMap<MonoFnKey, FnId>,
    queue: VecDeque<(MonoFnKey, FnId)>,
    adts: HashMap<(AdtRef, Vec<u32>, Vec<ScopeAddr>), AdtId>,
    unions: HashMap<Vec<TyId>, AdtId>,
    select_outcomes: HashMap<Vec<TyId>, AdtId>,
    dyns: HashMap<DynKey, DynId>,
    dyn_callables: HashMap<(zil_ir::body::ClosureKind, Vec<TyId>, TyId), DynId>,
    closures: HashMap<MonoClosureKey, ClosureId>,
    closure_queue: VecDeque<(MonoClosureKey, ClosureId)>,
    closure_fns: HashMap<MonoClosureKey, FnId>,
    closure_fn_queue: VecDeque<(MonoClosureKey, FnId)>,
    ensured: HashSet<TyId>,
    pub(super) seeded_fn_susp: Vec<bool>,
    pub(super) reused_fns: Option<Vec<bool>>,
    pub(super) fn_susp: Vec<bool>,
    pub(super) cl_susp: Vec<Vec<bool>>,
    pub(super) reinferring: Vec<FnRef>,
    /// Active owner scope context `(owner_fn, scope_addrs, scope_eq)` while lowering
    /// a function/closure signature or body so nested `lower_ty(TyData::Closure)`
    /// inherits the enclosing owner's scope addressing and aliasing partition.
    active_scope_ctx: Option<(FnRef, Vec<ScopeAddr>, Vec<u32>)>,
    /// Number of generic or scope-parameterized instantiation requests that hit
    /// an already-compiled shared canonical instance.
    pub mono_shared_hits: usize,
    /// Number of distinct generic or scope-parameterized function instances emitted.
    pub mono_distinct_instances: usize,
    /// Number of functions whose THIR was lazily inferred on demand during monomorphization.
    pub(crate) reinferred_roots: usize,
    /// Number of monomorphic function/closure instances newly lowered from THIR.
    pub(crate) rebuilt_instances: usize,
    /// Number of queued instances that could not be lowered due to missing THIR.
    pub(crate) missing_maps: usize,
    /// Functions whose CFG blocks were modified by `prune_non_suspending_cancel_edges`.
    pub(crate) pruned_cancel_fns: Vec<FnId>,
}

/// Owned pre-registered state extracted from `Mono` before running `infer_fn` on
/// dirty functions during incremental lowering.
pub(crate) struct MonoPreParts {
    pub(crate) module: Module,
    source_map: SourceMap,
    instances: HashMap<MonoFnKey, FnId>,
    queue: VecDeque<(MonoFnKey, FnId)>,
    adts: HashMap<(AdtRef, Vec<u32>, Vec<ScopeAddr>), AdtId>,
    unions: HashMap<Vec<TyId>, AdtId>,
    select_outcomes: HashMap<Vec<TyId>, AdtId>,
    dyns: HashMap<DynKey, DynId>,
    dyn_callables: HashMap<(zil_ir::body::ClosureKind, Vec<TyId>, TyId), DynId>,
    closures: HashMap<MonoClosureKey, ClosureId>,
    closure_queue: VecDeque<(MonoClosureKey, ClosureId)>,
    closure_fns: HashMap<MonoClosureKey, FnId>,
    closure_fn_queue: VecDeque<(MonoClosureKey, FnId)>,
    ensured: HashSet<TyId>,
    mono_shared_hits: usize,
    mono_distinct_instances: usize,
}

impl MonoPreParts {
    pub(crate) fn has_pending_work(&self) -> bool {
        !self.queue.is_empty()
            || !self.closure_queue.is_empty()
            || !self.closure_fn_queue.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DynKey {
    trait_ref: TraitRef,
    trait_args: Vec<Ty>,
    assoc_bindings: Vec<(String, Ty)>,
}

impl<'c, 'a, 'e> Mono<'c, 'a, 'e> {
    pub fn new(
        items: &'c Items<'a>,
        types: &'c mut Types,
        thir: &'c [Option<Rc<ThirFn>>],
        diags: &'c mut Vec<Diagnostic>,
        limits: Limits,
        ct: Option<&'e mut dyn ConstEvaluator>,
    ) -> Self {
        Self::new_with_store(
            items,
            types,
            ThirStore::ReadOnly(thir),
            Vec::new(),
            None,
            diags,
            limits,
            ct,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_with_store(
        items: &'c Items<'a>,
        types: &'c mut Types,
        thir: ThirStore<'c>,
        seeded_fn_susp: Vec<bool>,
        reused_fns: Option<Vec<bool>>,
        diags: &'c mut Vec<Diagnostic>,
        limits: Limits,
        ct: Option<&'e mut dyn ConstEvaluator>,
    ) -> Self {
        let (fn_susp, cl_susp) = if thir.as_slice().is_empty() {
            (Vec::new(), Vec::new())
        } else {
            crate::infer::compute_may_suspend_for_cancel_with_seeds(
                items,
                types,
                thir.as_slice(),
                &seeded_fn_susp,
                reused_fns.as_deref(),
            )
        };
        Mono {
            items,
            types,
            thir,
            diags,
            limits,
            ct,
            is_ct_eval: false,
            module: Module {
                target: zil_ir::body::ModuleTargetHeader::for_target(limits.target),
                ..Module::default()
            },
            source_map: SourceMap::default(),
            instances: HashMap::new(),
            queue: VecDeque::new(),
            adts: HashMap::new(),
            unions: HashMap::new(),
            select_outcomes: HashMap::new(),
            dyns: HashMap::new(),
            dyn_callables: HashMap::new(),
            closures: HashMap::new(),
            closure_queue: VecDeque::new(),
            closure_fns: HashMap::new(),
            closure_fn_queue: VecDeque::new(),
            ensured: HashSet::new(),
            seeded_fn_susp,
            reused_fns,
            fn_susp,
            cl_susp,
            reinferring: Vec::new(),
            active_scope_ctx: None,
            mono_shared_hits: 0,
            mono_distinct_instances: 0,
            reinferred_roots: 0,
            rebuilt_instances: 0,
            missing_maps: 0,
            pruned_cancel_fns: Vec::new(),
        }
    }

    pub(crate) fn into_pre_parts(self) -> MonoPreParts {
        MonoPreParts {
            module: self.module,
            source_map: self.source_map,
            instances: self.instances,
            queue: self.queue,
            adts: self.adts,
            unions: self.unions,
            select_outcomes: self.select_outcomes,
            dyns: self.dyns,
            dyn_callables: self.dyn_callables,
            closures: self.closures,
            closure_queue: self.closure_queue,
            closure_fns: self.closure_fns,
            closure_fn_queue: self.closure_fn_queue,
            ensured: self.ensured,
            mono_shared_hits: self.mono_shared_hits,
            mono_distinct_instances: self.mono_distinct_instances,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_from_pre_parts(
        parts: MonoPreParts,
        items: &'c Items<'a>,
        types: &'c mut Types,
        thir: &'c mut [Option<Rc<ThirFn>>],
        seeded_fn_susp: Vec<bool>,
        reused_fns: Vec<bool>,
        diags: &'c mut Vec<Diagnostic>,
        limits: Limits,
        ct: Option<&'e mut dyn ConstEvaluator>,
    ) -> Self {
        let (fn_susp, cl_susp) = if thir.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            crate::infer::compute_may_suspend_for_cancel_with_seeds(
                items,
                types,
                thir,
                &seeded_fn_susp,
                Some(&reused_fns),
            )
        };
        Mono {
            items,
            types,
            thir: ThirStore::Mutable(thir),
            diags,
            limits,
            ct,
            is_ct_eval: false,
            module: parts.module,
            source_map: parts.source_map,
            instances: parts.instances,
            queue: parts.queue,
            adts: parts.adts,
            unions: parts.unions,
            select_outcomes: parts.select_outcomes,
            dyns: parts.dyns,
            dyn_callables: parts.dyn_callables,
            closures: parts.closures,
            closure_queue: parts.closure_queue,
            closure_fns: parts.closure_fns,
            closure_fn_queue: parts.closure_fn_queue,
            ensured: parts.ensured,
            seeded_fn_susp,
            reused_fns: Some(reused_fns),
            fn_susp,
            cl_susp,
            reinferring: Vec::new(),
            active_scope_ctx: None,
            mono_shared_hits: parts.mono_shared_hits,
            mono_distinct_instances: parts.mono_distinct_instances,
            reinferred_roots: 0,
            rebuilt_instances: 0,
            missing_maps: 0,
            pruned_cancel_fns: Vec::new(),
        }
    }

    /// Returns cached THIR for `f`, lazily running `infer_fn` on demand when
    /// monomorphization requires a body (for example, a new scoped instantiation,
    /// `dyn` vtable slot, closure, or opaque return) of a root or generic template
    /// skipped during incremental inference.
    fn ensure_thir(&mut self, f: FnRef) -> Option<Rc<ThirFn>> {
        let idx = f.0 as usize;
        if let Some(existing) = self.thir.as_slice().get(idx).and_then(Option::as_ref) {
            return Some(Rc::clone(existing));
        }
        if !matches!(self.thir, ThirStore::Mutable(_)) || idx >= self.thir.as_slice().len() {
            return None;
        }
        if self.reinferring.contains(&f) {
            return None;
        }
        self.reinferring.push(f);
        let inferred = match &mut self.thir {
            ThirStore::Mutable(slice) => {
                let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut self.ct {
                    Some(c) => Some(&mut **c),
                    None => None,
                };
                crate::infer::infer_fn(
                    self.items,
                    self.types,
                    self.diags,
                    slice,
                    ct_ref,
                    self.limits,
                    f,
                )
            }
            ThirStore::ReadOnly(_) => None,
        };
        self.reinferring.pop();
        let rc = Rc::new(inferred?);
        if let ThirStore::Mutable(slice) = &mut self.thir {
            slice[idx] = Some(Rc::clone(&rc));
        }
        self.reinferred_roots += 1;
        let (fn_susp, cl_susp) = crate::infer::compute_may_suspend_for_cancel_with_seeds(
            self.items,
            self.types,
            self.thir.as_slice(),
            &self.seeded_fn_susp,
            self.reused_fns.as_deref(),
        );
        self.fn_susp = fn_susp;
        self.cl_susp = cl_susp;
        Some(rc)
    }

    pub(crate) fn adt_id_pub(&mut self, adt: AdtRef, span: Span) -> Option<AdtId> {
        self.adt_id(adt, span)
    }

    pub(crate) fn ensure_instance_pub(&mut self, ty: TyId) {
        self.ensure_instance(ty);
    }

    /// Registers a non-generic root function's `FnId` and `FnSig` without
    /// enqueueing it for body lowering yet (reused functions fill their body directly;
    /// dirty functions are later enqueued via [`Self::enqueue_registered_root`]).
    pub(crate) fn register_root_without_queue(&mut self, f: FnRef, span: Span) -> Option<FnId> {
        let id = self.instance(f, Vec::new(), span)?;
        if let Some((qkey, qid)) = self.queue.back()
            && qkey.fn_ref == f
            && qkey.args.is_empty()
            && qkey.scope_addrs.is_empty()
            && qkey.scope_eq.is_empty()
            && qkey.unshared_tag.is_none()
            && *qid == id
        {
            self.queue.pop_back();
        }
        Some(id)
    }

    pub(crate) fn enqueue_registered_root(&mut self, f: FnRef, id: FnId) {
        self.queue.push_back((
            MonoFnKey {
                fn_ref: f,
                args: Vec::new(),
                scope_addrs: Vec::new(),
                scope_eq: Vec::new(),
                unshared_tag: None,
            },
            id,
        ));
    }

    #[allow(dead_code)]
    pub fn ty_data(&self, ty: Ty) -> &TyData {
        self.types.data(ty)
    }

    /// Lowers all `extern "C"` declarations into `module.foreigns`.
    pub fn lower_foreigns(&mut self) {
        let foreigns = self.items.foreigns.clone();
        for f in foreigns {
            let mut params = Vec::new();
            for p in f.params {
                if let Some(t) = self.lower_ty(p, f.span) {
                    params.push(t);
                }
            }
            let result = self
                .lower_ty(f.result, f.span)
                .unwrap_or_else(|| self.module.tys.intern(TyKind::Unit));
            self.module.foreigns.push(ForeignDecl {
                symbol: f.symbol,
                abi: ForeignAbi::C,
                params,
                noescape_params: f.noescape_params,
                callback_role: f.callback_role,
                thread_async_driver_transfer: f.thread_async_driver_transfer,
                result,
            });
        }
    }

    /// Requests the instance of `f` at closed `args` with default (`Native`) scope addressing.
    pub fn instance(&mut self, f: FnRef, args: Vec<Ty>, span: Span) -> Option<FnId> {
        self.instance_scoped(f, args, Vec::new(), span)
    }

    /// Requests the instance of `f` at closed `args` and concrete `scope_addrs`.
    pub fn instance_scoped(
        &mut self,
        f: FnRef,
        args: Vec<Ty>,
        scope_addrs: Vec<ScopeAddr>,
        span: Span,
    ) -> Option<FnId> {
        self.instance_scoped_with_sharing(f, args, scope_addrs, &[], &[], &[], None, span)
    }

    /// Requests the canonical shared instance of `f` at closed `args`, concrete
    /// `scope_addrs`, scope aliasing equivalence partition `scope_eq`, caller
    /// scope partition `caller_scope_eq`, and caller-to-callee seeded region map.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn instance_scoped_with_sharing(
        &mut self,
        f: FnRef,
        args: Vec<Ty>,
        scope_addrs: Vec<ScopeAddr>,
        scope_eq: &[u32],
        caller_scope_eq: &[u32],
        seeded_region_map: &[(u32, u32)],
        unshared_tag: Option<u64>,
        span: Span,
    ) -> Option<FnId> {
        let decl_region_count = self.items.func(f).region_params.len() as u32;
        let is_generic_or_scoped = !self.items.func(f).generics.is_empty() || decl_region_count > 0;
        let key = canonicalize_mono_fn_key(
            self.items,
            self.types,
            self.limits,
            f,
            args,
            &scope_addrs,
            scope_eq,
            caller_scope_eq,
            seeded_region_map,
            unshared_tag,
        );
        if let Some(id) = self.instances.get(&key) {
            if is_generic_or_scoped {
                self.mono_shared_hits += 1;
            }
            return Some(*id);
        }
        if self.module.functions.len() >= self.limits.instances {
            self.diags
                .push(diag::limit("too many function instances", span));
            return None;
        }
        let decl = self.items.func(f);
        let addr_len = (decl_region_count as usize).max(key.scope_addrs.len());
        let addr_specs: Vec<ScopeAddrSpec> = (0..addr_len)
            .map(|i| {
                ScopeAddrSpec::Concrete(
                    key.scope_addrs.get(i).copied().unwrap_or(ScopeAddr::Native),
                )
            })
            .collect();
        let prev_scope_ctx =
            self.active_scope_ctx
                .replace((f, key.scope_addrs.clone(), key.scope_eq.clone()));
        let mut params = Vec::new();
        for p in &decl.params {
            let mut t = self.types.subst(p.ty, &key.args);
            if !addr_specs.is_empty() {
                t = self.types.subst_scope_addrs(t, &addr_specs);
            }
            let Some(lowered_p) = self.lower_ty(t, span) else {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            };
            params.push(lowered_p);
        }
        let mut r = self.types.subst(decl.result, &key.args);
        if !addr_specs.is_empty() {
            r = self.types.subst_scope_addrs(r, &addr_specs);
        }
        // Append hidden arena references for placing scope parameters (`&mut ScopeArena`)
        // and non-native compact scope parameters (`&ScopeArena`).
        let placing_params = decl.placing_scope_params.clone();
        for r_idx in 0..decl_region_count {
            let addr = key
                .scope_addrs
                .get(r_idx as usize)
                .copied()
                .unwrap_or(ScopeAddr::Native);
            let placing = placing_params.contains(&r_idx);
            if placing || addr != ScopeAddr::Native {
                let arena_ty = self
                    .module
                    .tys
                    .intern(TyKind::Opaque(OpaqueTy::ScopeArena { addr }));
                let ref_ty = self.module.tys.intern(TyKind::Ref {
                    region: Region::Param(r_idx),
                    mutability: if placing {
                        Mutability::Exclusive
                    } else {
                        Mutability::Shared
                    },
                    pointee: arena_ty,
                });
                params.push(ref_ty);
            }
        }
        // Append hidden `&mut AsyncTaskScope` references for cross-function `go@s` parameters.
        let task_scope_params = decl.task_scope_params.clone();
        for r_idx in task_scope_params {
            let scope_ty = self
                .module
                .tys
                .intern(TyKind::Opaque(OpaqueTy::AsyncTaskScope {
                    region: Region::Param(r_idx),
                }));
            let ref_ty = self.module.tys.intern(TyKind::Ref {
                region: Region::Param(r_idx),
                mutability: Mutability::Exclusive,
                pointee: scope_ty,
            });
            params.push(ref_ty);
        }
        if decl_region_count > 0 && decl.generics.iter().any(|g| g.callable.is_some()) {
            let mut param_regions: HashSet<u32> = HashSet::new();
            for &pt in &params {
                for pr in self.module.tys.regions_in(pt) {
                    param_regions.insert(pr);
                }
            }
            let mut res_region_map: Vec<Option<u32>> = (0..decl_region_count).map(Some).collect();
            let mut changed = false;
            for r_idx in 0..decl_region_count {
                if !param_regions.contains(&r_idx) {
                    res_region_map[r_idx as usize] = None;
                    changed = true;
                }
            }
            if changed {
                r = self.types.subst_regions(r, &res_region_map);
            }
        }
        let result = match self.lower_ty(r, span) {
            Some(rt) => rt,
            None => {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            }
        };
        self.active_scope_ctx = prev_scope_ctx;
        let role = match decl.role {
            FnRoleSpec::Normal => {
                if decl.self_ty.is_some()
                    && let Some(&p0) = params.first()
                    && let Some(TyKind::Adt { adt, .. }) = self.module.tys.get(p0)
                    && self.module.tys.adt(*adt).is_linear
                {
                    FnRole::LinearMethod(*adt)
                } else {
                    FnRole::Normal
                }
            }
            FnRoleSpec::Drop(adt) => FnRole::Drop(self.adt_id(adt, span)?),
            FnRoleSpec::Abandon(adt) => FnRole::Abandon(self.adt_id(adt, span)?),
        };
        let resume_mode = decl.resume_mode;
        let state_contracts = decl.state_contracts.clone();
        let id = FnId::from_index(self.module.functions.len());
        let mut name = decl.name.clone();
        if !key.args.is_empty() {
            name.push_str(&format_mono_args_tag(self.types, self.items, &key.args));
        }
        if !key.scope_addrs.is_empty() {
            name.push_str(&format_scope_addr_tag(&key.scope_addrs));
        }
        if !key.scope_eq.is_empty() {
            name.push_str(&format_scope_eq_tag(&key.scope_eq));
        }
        if let Some(tag) = key.unshared_tag {
            name.push_str(&format!("$ns_{tag:016x}"));
        }
        let region_params =
            decl_region_count.max(max_region_param_count(&self.module.tys, &params, result));
        self.module.functions.push(Function {
            name,
            sig: FnSig {
                params,
                result,
                type_params: 0,
                region_params,
                role,
                resume_mode,
                state_contracts,
            },
            body: Body {
                param_count: 0,
                locals: Vec::new(),
                captures: Vec::new(),
                closure: None,
                result,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: Vec::new(),
            },
        });
        if is_generic_or_scoped {
            self.mono_distinct_instances += 1;
        }
        self.instances.insert(key.clone(), id);
        self.queue.push_back((key, id));
        Some(id)
    }

    /// Instantiates a dedicated `FnRole::DynSlotImpl` vtable entry for
    /// `(dyn_id, concrete_ty, slot)` whose declaration span remains anchored
    /// to the concrete `impl Trait for ConcreteType` method AST node.
    fn instance_dyn_slot(
        &mut self,
        f: FnRef,
        args: Vec<Ty>,
        dyn_id: DynId,
        concrete_ty: TyId,
        slot: u32,
        span: Span,
    ) -> Option<FnId> {
        if self.module.functions.len() >= self.limits.instances {
            self.diags
                .push(diag::limit("too many function instances", span));
            return None;
        }
        let decl = self.items.func(f);
        let decl_region_count = decl.region_params.len() as u32;
        let args = if self.limits.share_generics && !args.is_empty() {
            self.types
                .canonicalize_regions_for_sharing(&args, decl_region_count, &[], &[])
        } else {
            args
        };
        let mut params = Vec::new();
        for p in &decl.params {
            let t = self.types.subst(p.ty, &args);
            params.push(self.lower_ty(t, span)?);
        }
        let r = self.types.subst(decl.result, &args);
        let result = self.lower_ty(r, span)?;
        let id = FnId::from_index(self.module.functions.len());
        let name = format!("{}::dyn_slot#{slot}", decl.name);
        let region_params = (decl.region_params.len() as u32).max(max_region_param_count(
            &self.module.tys,
            &params,
            result,
        ));
        let slot_sync_only = self
            .module
            .tys
            .get_dyn(dyn_id)
            .and_then(|d| d.slots.get(slot as usize))
            .is_some_and(|s| s.sync_only);
        let mut state_contracts = decl.state_contracts.clone();
        if slot_sync_only && !state_contracts.contains(&zil_ir::body::StateContractClause::SyncOnly)
        {
            state_contracts.push(zil_ir::body::StateContractClause::SyncOnly);
        }
        self.module.functions.push(Function {
            name,
            sig: FnSig {
                params,
                result,
                type_params: 0,
                region_params,
                role: FnRole::DynSlotImpl {
                    dyn_id,
                    concrete_ty,
                    slot,
                },
                resume_mode: ResumeMode::Local,
                state_contracts,
            },
            body: Body {
                param_count: 0,
                locals: Vec::new(),
                captures: Vec::new(),
                closure: None,
                result,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: Vec::new(),
            },
        });
        self.queue.push_back((
            MonoFnKey {
                fn_ref: f,
                args,
                scope_addrs: Vec::new(),
                scope_eq: Vec::new(),
                unshared_tag: None,
            },
            id,
        ));
        Some(id)
    }

    /// Registers a closure `(owner, args, scope_addrs, scope_eq, cid)` on demand
    /// and queues its body, preserving the enclosing owner's scope addressing modes
    /// and scope aliasing partition.
    fn ensure_closure_scoped(
        &mut self,
        owner: FnRef,
        args: Vec<Ty>,
        scope_addrs: &[ScopeAddr],
        scope_eq: &[u32],
        cid: ClosureRef,
        span: Span,
    ) -> Option<ClosureId> {
        let owner_region_count = self.items.func(owner).region_params.len() as u32;
        let canon_addrs = canonicalize_scope_addrs(scope_addrs);
        let canon_eq = canonicalize_scope_eq(scope_eq);
        let canon_args = if self.limits.share_generics && !args.is_empty() {
            self.types
                .canonicalize_regions_for_sharing(&args, owner_region_count, &canon_eq, &[])
        } else {
            args
        };
        let key = MonoClosureKey {
            owner,
            args: canon_args,
            scope_addrs: canon_addrs,
            scope_eq: canon_eq,
            cid,
        };
        if let Some(&id) = self.closures.get(&key) {
            if !key.args.is_empty() || owner_region_count > 0 {
                self.mono_shared_hits += 1;
            }
            return Some(id);
        }
        let thir = self.ensure_thir(owner)?;
        let c = thir.closures.get(cid.0 as usize)?;
        let addr_len = (owner_region_count as usize).max(key.scope_addrs.len());
        let addr_specs: Vec<ScopeAddrSpec> = (0..addr_len)
            .map(|i| {
                ScopeAddrSpec::Concrete(
                    key.scope_addrs.get(i).copied().unwrap_or(ScopeAddr::Native),
                )
            })
            .collect();
        let prev_scope_ctx =
            self.active_scope_ctx
                .replace((owner, key.scope_addrs.clone(), key.scope_eq.clone()));
        let mut capture_tys = Vec::with_capacity(c.capture_tys.len());
        for t in &c.capture_tys {
            let mut t = self.types.subst(*t, &key.args);
            if !addr_specs.is_empty() {
                t = self.types.subst_scope_addrs(t, &addr_specs);
            }
            let Some(lt) = self.lower_ty(t, span) else {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            };
            capture_tys.push(lt);
        }
        for (r_idx, addr) in compact_closure_arena_regions(owner_region_count, &key.scope_addrs) {
            let arena_ty = self
                .module
                .tys
                .intern(TyKind::Opaque(OpaqueTy::ScopeArena { addr }));
            let ref_ty = self.module.tys.intern(TyKind::Ref {
                region: Region::Param(r_idx),
                mutability: Mutability::Shared,
                pointee: arena_ty,
            });
            capture_tys.push(ref_ty);
        }
        let mut param_tys = Vec::with_capacity(c.param_tys.len());
        for t in &c.param_tys {
            let mut t = self.types.subst(*t, &key.args);
            if !addr_specs.is_empty() {
                t = self.types.subst_scope_addrs(t, &addr_specs);
            }
            let Some(lt) = self.lower_ty(t, span) else {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            };
            param_tys.push(lt);
        }
        let mut r = self.types.subst(c.result, &key.args);
        if !addr_specs.is_empty() {
            r = self.types.subst_scope_addrs(r, &addr_specs);
        }
        let result = match self.lower_ty(r, span) {
            Some(rt) => rt,
            None => {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            }
        };
        self.active_scope_ctx = prev_scope_ctx;
        let def_id = self.module.tys.add_closure(ClosureDef {
            kind: c.kind,
            type_params: 0,
            captures: capture_tys,
            params: param_tys,
            result,
        });
        self.closures.insert(key.clone(), def_id);
        self.closure_queue.push_back((key, def_id));
        Some(def_id)
    }

    fn ensure_closure_fn_scoped(
        &mut self,
        owner: FnRef,
        args: Vec<Ty>,
        scope_addrs: &[ScopeAddr],
        scope_eq: &[u32],
        cid: ClosureRef,
        span: Span,
    ) -> Option<FnId> {
        let owner_region_count = self.items.func(owner).region_params.len() as u32;
        let key = canonicalize_mono_closure_key(
            self.items,
            self.types,
            self.limits,
            owner,
            args,
            scope_addrs,
            scope_eq,
            cid,
        );
        if let Some(&id) = self.closure_fns.get(&key) {
            if !key.args.is_empty() || owner_region_count > 0 {
                self.mono_shared_hits += 1;
            }
            return Some(id);
        }
        if self.module.functions.len() >= self.limits.instances {
            self.diags
                .push(diag::limit("too many function instances", span));
            return None;
        }
        let thir = self.ensure_thir(owner)?;
        let c = thir.closures.get(cid.0 as usize)?;
        let addr_len = (owner_region_count as usize).max(key.scope_addrs.len());
        let addr_specs: Vec<ScopeAddrSpec> = (0..addr_len)
            .map(|i| {
                ScopeAddrSpec::Concrete(
                    key.scope_addrs.get(i).copied().unwrap_or(ScopeAddr::Native),
                )
            })
            .collect();
        let prev_scope_ctx =
            self.active_scope_ctx
                .replace((owner, key.scope_addrs.clone(), key.scope_eq.clone()));
        let mut param_tys = Vec::with_capacity(c.param_tys.len());
        for t in &c.param_tys {
            let mut t = self.types.subst(*t, &key.args);
            if !addr_specs.is_empty() {
                t = self.types.subst_scope_addrs(t, &addr_specs);
            }
            let Some(lt) = self.lower_ty(t, span) else {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            };
            param_tys.push(lt);
        }
        let mut r = self.types.subst(c.result, &key.args);
        if !addr_specs.is_empty() {
            r = self.types.subst_scope_addrs(r, &addr_specs);
        }
        let result = match self.lower_ty(r, span) {
            Some(rt) => rt,
            None => {
                self.active_scope_ctx = prev_scope_ctx;
                return None;
            }
        };
        self.active_scope_ctx = prev_scope_ctx;
        let region_params =
            owner_region_count.max(max_region_param_count(&self.module.tys, &param_tys, result));
        let sig = FnSig {
            params: param_tys,
            result,
            type_params: 0,
            region_params,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        };
        let owner_name = self.items.func(owner).name.clone();
        let mut name = format!("{owner_name}::$fn_closure#{}", cid.0);
        if !key.args.is_empty() {
            name.push_str(&format_mono_args_tag(self.types, self.items, &key.args));
        }
        if !key.scope_addrs.is_empty() {
            name.push_str(&format_scope_addr_tag(&key.scope_addrs));
        }
        if !key.scope_eq.is_empty() {
            name.push_str(&format_scope_eq_tag(&key.scope_eq));
        }
        let id = FnId::from_index(self.module.functions.len());
        self.module.functions.push(Function {
            name,
            sig,
            body: Body {
                param_count: 0,
                locals: Vec::new(),
                captures: Vec::new(),
                closure: None,
                result,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: Vec::new(),
            },
        });
        self.closure_fns.insert(key.clone(), id);
        self.closure_fn_queue.push_back((key, id));
        Some(id)
    }

    /// Builds every requested function and closure instance and prunes dead cancel edges.
    pub fn run(&mut self) {
        let _ = self.run_with_cancel(None);
    }

    /// Cancellation-aware variant of [`Self::run`]. Returns `true` if cancelled.
    pub fn run_with_cancel(&mut self, cancel: Option<&zil_base::CancellationToken>) -> bool {
        if self.drain_queues_with_cancel(cancel) {
            return true;
        }
        if cancel.is_some_and(zil_base::CancellationToken::is_cancelled) {
            return true;
        }
        self.prune_non_suspending_cancel_edges();
        cancel.is_some_and(zil_base::CancellationToken::is_cancelled)
    }

    /// Drains the function, closure, and closure-fn lowering queues without yet
    /// running whole-module cancel-edge pruning (used between incremental waves).
    pub(crate) fn drain_queues_with_cancel(
        &mut self,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> bool {
        let is_cancelled = || cancel.is_some_and(zil_base::CancellationToken::is_cancelled);
        while !self.queue.is_empty()
            || !self.closure_queue.is_empty()
            || !self.closure_fn_queue.is_empty()
        {
            if is_cancelled() {
                return true;
            }
            while let Some((key, id)) = self.queue.pop_front() {
                if is_cancelled() {
                    return true;
                }
                let f = key.fn_ref;
                let Some(thir) = self.ensure_thir(f) else {
                    self.missing_maps += 1;
                    continue;
                };
                let has_mono_args = !key.args.is_empty();
                let sig = self.module.functions[id.index()].sig.clone();
                let prev_scope_ctx = self.active_scope_ctx.replace((
                    f,
                    key.scope_addrs.clone(),
                    key.scope_eq.clone(),
                ));
                let mut b =
                    Builder::new(self, f, &thir, key.args, key.scope_addrs, key.scope_eq, sig);
                b.function(&thir);
                let (body, eval_rels) = b.finish();
                self.active_scope_ctx = prev_scope_ctx;
                let decl = self.items.func(f);
                let decl_span = decl.ast.span;
                let module_path = self.items.modules[decl.module.0 as usize].path.clone();
                let origin = if decl.self_ty.is_some() {
                    zil_ir::body::FunctionOrigin::Method
                } else if has_mono_args
                    || !decl.generics.is_empty()
                    || !decl.region_params.is_empty()
                    || !decl.ast.generics.is_empty()
                {
                    zil_ir::body::FunctionOrigin::Specialized
                } else if matches!(decl.role, FnRoleSpec::Normal) {
                    zil_ir::body::FunctionOrigin::TopLevel
                } else {
                    zil_ir::body::FunctionOrigin::Synthesized
                };
                self.source_map.functions.push(build_fn_source_map(
                    id,
                    module_path,
                    decl_span,
                    origin,
                    &body,
                    eval_rels,
                ));
                self.module.functions[id.index()].body = body;
                self.rebuilt_instances += 1;
            }
            while let Some((key, def_id)) = self.closure_queue.pop_front() {
                if is_cancelled() {
                    return true;
                }
                let owner = key.owner;
                let cid = key.cid;
                let Some(thir) = self.ensure_thir(owner) else {
                    self.missing_maps += 1;
                    continue;
                };
                let Some(c) = thir.closures.get(cid.0 as usize) else {
                    self.missing_maps += 1;
                    continue;
                };
                let def = self
                    .module
                    .tys
                    .closure(def_id)
                    .cloned()
                    .expect("registered");
                let mut sig_tys = def.params.clone();
                sig_tys.extend_from_slice(&def.captures);
                let region_params = (self.items.func(owner).region_params.len() as u32).max(
                    max_region_param_count(&self.module.tys, &sig_tys, def.result),
                );
                let csig = FnSig {
                    params: def.params.clone(),
                    result: def.result,
                    type_params: 0,
                    region_params,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                };
                let cthir = ThirFn {
                    locals: c.locals.clone(),
                    params: c.params.clone(),
                    body: c.body.clone(),
                    closures: Vec::new(),
                    opaque_return: None,
                    opaque_return_ty: None,
                };
                let prev_scope_ctx = self.active_scope_ctx.replace((
                    owner,
                    key.scope_addrs.clone(),
                    key.scope_eq.clone(),
                ));
                let name_args = key.args.clone();
                let name_addrs = key.scope_addrs.clone();
                let name_eq = key.scope_eq.clone();
                let mut cb = Builder::new(
                    self,
                    owner,
                    &cthir,
                    key.args,
                    key.scope_addrs,
                    key.scope_eq,
                    csig.clone(),
                );
                cb.captures = def.captures;
                cb.closure_id = Some(def_id);
                cb.function(&cthir);
                let (cbody, ceval_rels) = cb.finish();
                self.active_scope_ctx = prev_scope_ctx;
                let owner_decl = self.items.func(owner);
                let mut cname = format!("{}::$closure#{}", owner_decl.name, cid.0);
                if !name_args.is_empty() {
                    cname.push_str(&format_mono_args_tag(self.types, self.items, &name_args));
                }
                if !name_addrs.is_empty() {
                    cname.push_str(&format_scope_addr_tag(&name_addrs));
                }
                if !name_eq.is_empty() {
                    cname.push_str(&format_scope_eq_tag(&name_eq));
                }
                let closure_fn_id = FnId::from_index(self.module.functions.len());
                let owner_mod_path = self.items.modules[owner_decl.module.0 as usize]
                    .path
                    .clone();
                self.source_map.functions.push(build_fn_source_map(
                    closure_fn_id,
                    owner_mod_path,
                    owner_decl.ast.span,
                    zil_ir::body::FunctionOrigin::Synthesized,
                    &cbody,
                    ceval_rels,
                ));
                self.module.functions.push(Function {
                    name: cname,
                    sig: csig,
                    body: cbody,
                });
                self.rebuilt_instances += 1;
            }
            while let Some((key, fn_id)) = self.closure_fn_queue.pop_front() {
                if is_cancelled() {
                    return true;
                }
                let owner = key.owner;
                let cid = key.cid;
                let Some(thir) = self.ensure_thir(owner) else {
                    self.missing_maps += 1;
                    continue;
                };
                let Some(c) = thir.closures.get(cid.0 as usize) else {
                    self.missing_maps += 1;
                    continue;
                };
                let sig = self.module.functions[fn_id.index()].sig.clone();
                let cthir = ThirFn {
                    locals: c.locals.clone(),
                    params: c.params.clone(),
                    body: c.body.clone(),
                    closures: Vec::new(),
                    opaque_return: None,
                    opaque_return_ty: None,
                };
                let prev_scope_ctx = self.active_scope_ctx.replace((
                    owner,
                    key.scope_addrs.clone(),
                    key.scope_eq.clone(),
                ));
                let mut cb = Builder::new(
                    self,
                    owner,
                    &cthir,
                    key.args,
                    key.scope_addrs,
                    key.scope_eq,
                    sig,
                );
                cb.function(&cthir);
                let (cbody, ceval_rels) = cb.finish();
                self.active_scope_ctx = prev_scope_ctx;
                let owner_decl = self.items.func(owner);
                let decl_span = owner_decl.ast.span;
                let owner_mod_path = self.items.modules[owner_decl.module.0 as usize]
                    .path
                    .clone();
                self.source_map.functions.push(build_fn_source_map(
                    fn_id,
                    owner_mod_path,
                    decl_span,
                    zil_ir::body::FunctionOrigin::Synthesized,
                    &cbody,
                    ceval_rels,
                ));
                self.module.functions[fn_id.index()].body = cbody;
                self.rebuilt_instances += 1;
            }
        }
        false
    }

    /// Strips conservative `Terminator::Call { cancel: Some(...) }` edges whose
    /// concrete monomorphized callee cannot actually suspend, then compacts any
    /// unreachable cancel blocks and remaps `source_map` block coordinates.
    fn prune_non_suspending_cancel_edges(&mut self) {
        fn is_susp_intrinsic(op: IntrinsicOp) -> bool {
            matches!(
                op,
                IntrinsicOp::YieldNow
                    | IntrinsicOp::TaskScopeWait
                    | IntrinsicOp::TaskScopeCancelWait
                    | IntrinsicOp::TaskWait
                    | IntrinsicOp::TaskCancel
                    | IntrinsicOp::SelectRace
                    | IntrinsicOp::TryJoin
                    | IntrinsicOp::AsyncBlocking
                    | IntrinsicOp::AsyncSleepUntil
                    | IntrinsicOp::AsyncWaitI32
                    | IntrinsicOp::AsyncWaitI64
                    | IntrinsicOp::AsyncWaitTaskScope
                    | IntrinsicOp::AsyncIoWait
            )
        }
        fn resolve_cl_fn(
            module: &Module,
            body: &Body,
            place: &Place,
            cl_to_fn: &HashMap<ClosureId, FnId>,
        ) -> Option<FnId> {
            let cx = body.cx(&module.tys);
            let mut ty = zil_ir::body::type_place(place, &cx).ok()?.ty();
            for _ in 0..4 {
                if let Some(TyKind::Ref { pointee, .. }) = module.tys.get(ty) {
                    ty = *pointee;
                } else if let Some(TyKind::Closure { def, .. }) = module.tys.get(ty) {
                    return cl_to_fn.get(def).copied();
                } else {
                    return None;
                }
            }
            None
        }
        fn dyn_slot_susp(module: &Module, body: &Body, object: &Operand, slot: u32) -> bool {
            let p = match object {
                Operand::Copy(p) | Operand::Move(p) => p,
                Operand::Const(_) | Operand::Pooled(_) => return true,
            };
            let cx = body.cx(&module.tys);
            let Ok(pt) = zil_ir::body::type_place(p, &cx) else {
                return true;
            };
            let mut ty = pt.ty();
            for _ in 0..4 {
                if let Some(TyKind::Ref { pointee, .. }) = module.tys.get(ty) {
                    ty = *pointee;
                } else if let Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) =
                    module.tys.get(ty)
                {
                    return module
                        .tys
                        .get_dyn(*def)
                        .and_then(|d| d.slots.get(slot as usize))
                        .is_none_or(|s| !s.sync_only);
                } else {
                    return true;
                }
            }
            true
        }
        let has_any_cancel = self.module.functions.iter().any(|func| {
            func.body.blocks.iter().any(|b| {
                matches!(
                    b.terminator,
                    Terminator::Call {
                        cancel: Some(_),
                        ..
                    }
                )
            })
        });
        if !has_any_cancel {
            return;
        }
        let n = self.module.functions.len();
        let mut cl_to_fn: HashMap<ClosureId, FnId> = HashMap::new();
        for (i, func) in self.module.functions.iter().enumerate() {
            if let Some(cid) = func.body.closure {
                cl_to_fn.insert(cid, FnId::from_index(i));
            }
        }
        let mut susp = vec![false; n];
        let mut changed = true;
        while changed {
            changed = false;
            for (fi, func) in self.module.functions.iter().enumerate() {
                if susp[fi] {
                    continue;
                }
                let found = func.body.blocks.iter().any(|b| {
                    if let Terminator::Call { callee, .. } = &b.terminator {
                        match callee {
                            Callee::Intrinsic(op) => is_susp_intrinsic(*op),
                            Callee::Direct(t) => t.index() < n && susp[t.index()],
                            Callee::Closure { closure, .. } => {
                                resolve_cl_fn(&self.module, &func.body, closure, &cl_to_fn)
                                    .is_some_and(|cfn| susp[cfn.index()])
                            }
                            Callee::DynSlot { object, slot } => {
                                dyn_slot_susp(&self.module, &func.body, object, *slot)
                            }
                            Callee::Indirect(_) | Callee::Foreign(_) => false,
                        }
                    } else {
                        false
                    }
                });
                if found {
                    susp[fi] = true;
                    changed = true;
                }
            }
        }

        let mut sm_by_fn: Option<HashMap<FnId, usize>> = None;

        for fi in 0..n {
            if self.module.functions[fi].body.blocks.is_empty() {
                continue;
            }
            // Collect calls whose cancel edge can be stripped without borrowing `self.module` mutably.
            let mut strip_blocks: Vec<usize> = Vec::new();
            {
                let func = &self.module.functions[fi];
                for (bi, blk) in func.body.blocks.iter().enumerate() {
                    if let Terminator::Call {
                        callee,
                        cancel: Some(_),
                        ..
                    } = &blk.terminator
                    {
                        let callee_susp = match callee {
                            Callee::Intrinsic(op) => is_susp_intrinsic(*op),
                            Callee::Direct(t) => t.index() < n && susp[t.index()],
                            Callee::Closure { closure, .. } => {
                                resolve_cl_fn(&self.module, &func.body, closure, &cl_to_fn)
                                    .is_some_and(|cfn| susp[cfn.index()])
                            }
                            Callee::DynSlot { object, slot } => {
                                dyn_slot_susp(&self.module, &func.body, object, *slot)
                            }
                            Callee::Indirect(_) | Callee::Foreign(_) => false,
                        };
                        if !callee_susp {
                            strip_blocks.push(bi);
                        }
                    }
                }
            }
            if strip_blocks.is_empty() {
                continue;
            }
            self.pruned_cancel_fns.push(FnId::from_index(fi));
            let body = &mut self.module.functions[fi].body;
            for bi in strip_blocks {
                if let Terminator::Call { cancel, .. } = &mut body.blocks[bi].terminator {
                    *cancel = None;
                }
            }
            // Compact unreachable blocks created by stripping dead cancel edges.
            let bcount = body.blocks.len();
            let mut reachable = vec![false; bcount];
            let mut work = VecDeque::new();
            reachable[0] = true;
            work.push_back(0usize);
            while let Some(cur) = work.pop_front() {
                let mut push_bb = |bb: BlockId| {
                    let i = bb.index();
                    if i < bcount && !reachable[i] {
                        reachable[i] = true;
                        work.push_back(i);
                    }
                };
                match &body.blocks[cur].terminator {
                    Terminator::Goto { target: t } => push_bb(*t),
                    Terminator::Switch {
                        arms, otherwise, ..
                    } => {
                        for (_, t) in arms {
                            push_bb(*t);
                        }
                        push_bb(*otherwise);
                    }
                    Terminator::Call { target, cancel, .. } => {
                        push_bb(*target);
                        if let Some(c) = cancel {
                            push_bb(*c);
                        }
                    }
                    Terminator::Assert { target, .. } => push_bb(*target),
                    Terminator::Return { .. } | Terminator::Trap(_) | Terminator::Unreachable => {}
                }
            }
            if reachable.iter().all(|&r| r) {
                continue;
            }
            let mut remap: Vec<Option<BlockId>> = vec![None; bcount];
            let mut new_blocks = Vec::with_capacity(bcount);
            for (old_idx, blk) in body.blocks.drain(..).enumerate() {
                if reachable[old_idx] {
                    let new_id = BlockId(new_blocks.len() as u32);
                    remap[old_idx] = Some(new_id);
                    new_blocks.push(blk);
                }
            }
            let map_bb = |bb: &mut BlockId| {
                if let Some(new_id) = remap.get(bb.index()).copied().flatten() {
                    *bb = new_id;
                }
            };
            for blk in &mut new_blocks {
                match &mut blk.terminator {
                    Terminator::Goto { target: t } => map_bb(t),
                    Terminator::Switch {
                        arms, otherwise, ..
                    } => {
                        for (_, t) in arms {
                            map_bb(t);
                        }
                        map_bb(otherwise);
                    }
                    Terminator::Call { target, cancel, .. } => {
                        map_bb(target);
                        if let Some(c) = cancel {
                            map_bb(c);
                        }
                    }
                    Terminator::Assert { target, .. } => map_bb(target),
                    Terminator::Return { .. } | Terminator::Trap(_) | Terminator::Unreachable => {}
                }
            }
            body.blocks = new_blocks;
            let sm_map = sm_by_fn.get_or_insert_with(|| {
                let mut m = HashMap::with_capacity(self.source_map.functions.len());
                for (idx, sm) in self.source_map.functions.iter().enumerate() {
                    m.insert(sm.function, idx);
                }
                m
            });
            if let Some(&sm_idx) = sm_map.get(&FnId::from_index(fi)) {
                let sm = &mut self.source_map.functions[sm_idx];
                sm.spans.retain_mut(|(loc, _)| {
                    if let Some(new_id) = remap.get(loc.block.index()).copied().flatten() {
                        loc.block = new_id;
                        true
                    } else {
                        false
                    }
                });
                sm.relations.retain_mut(|rel| match rel {
                    SourceRelation::Binding { .. } => true,
                    SourceRelation::FieldSelect { at, .. }
                    | SourceRelation::Evaluation { at, .. }
                    | SourceRelation::ResourceOp { at, .. } => {
                        if let Some(new_id) = remap.get(at.block.index()).copied().flatten() {
                            at.block = new_id;
                            true
                        } else {
                            false
                        }
                    }
                });
            }
        }
    }

    // ---- types -------------------------------------------------------------

    fn adt_id(&mut self, adt: AdtRef, span: Span) -> Option<AdtId> {
        self.adt_id_for_scoped(adt, &[], &[], span)
    }

    fn adt_id_for(&mut self, adt: AdtRef, args: &[Ty], span: Span) -> Option<AdtId> {
        self.adt_id_for_scoped(adt, args, &[], span)
    }

    fn adt_id_for_scoped(
        &mut self,
        adt: AdtRef,
        args: &[Ty],
        scope_addrs: &[ScopeAddr],
        span: Span,
    ) -> Option<AdtId> {
        let decl = self.items.adt(adt);
        let has_const = args
            .iter()
            .any(|&t| matches!(self.types.data(t), TyData::ConstU32(_)));
        let mut const_key = Vec::new();
        let mut const_subst = Vec::new();
        if has_const {
            for (i, _) in decl.generics.iter().enumerate() {
                if let Some(&t) = args.get(i)
                    && let TyData::ConstU32(n) = *self.types.data(t)
                {
                    const_key.push(n);
                    const_subst.push(self.types.intern(TyData::ConstU32(n)));
                } else {
                    const_subst.push(self.types.intern(TyData::Param(i as u32)));
                }
            }
        }
        let canon_addrs = canonicalize_scope_addrs(scope_addrs);
        let key = (adt, const_key.clone(), canon_addrs.clone());
        if let Some(id) = self.adts.get(&key) {
            return Some(*id);
        }
        let mut name = if const_key.is_empty() {
            decl.name.clone()
        } else {
            let suffix: Vec<String> = const_key.iter().map(|n| n.to_string()).collect();
            format!("{}${}", decl.name, suffix.join("_"))
        };
        if !canon_addrs.is_empty() {
            name.push_str(&format_scope_addr_tag(&canon_addrs));
        }
        let id = self.module.tys.add_adt(AdtDef {
            name: name.clone(),
            kind: decl.kind,
            type_params: decl.generics.len() as u32,
            region_params: 0,
            variants: Vec::new(),
            user_drop: decl.user_drop,
            is_linear: decl.is_linear,
            not_send: decl.not_send,
            not_share: decl.not_share,
            scope_addr: decl.scope_addr,
            min_align: decl.min_align,
        });
        self.adts.insert(key, id);
        let addr_specs: Vec<ScopeAddrSpec> = canon_addrs
            .iter()
            .map(|&a| ScopeAddrSpec::Concrete(a))
            .collect();
        let mut variants = Vec::new();
        for v in &decl.variants {
            let mut fields = Vec::new();
            for f in &v.fields {
                let mut fty = if has_const {
                    self.types.subst(f.ty, &const_subst)
                } else {
                    f.ty
                };
                if !addr_specs.is_empty() {
                    fty = self.types.subst_scope_addrs(fty, &addr_specs);
                }
                fields.push(FieldDef {
                    name: f.name.clone(),
                    ty: self.lower_ty(fty, span)?,
                    self_pool_field: f.self_pool_field.map(FieldIdx),
                });
            }
            variants.push(VariantDef {
                name: v.name.clone(),
                fields,
            });
        }
        self.module.tys.set_adt(
            id,
            AdtDef {
                name,
                kind: decl.kind,
                type_params: decl.generics.len() as u32,
                region_params: decl.region_params,
                variants,
                user_drop: decl.user_drop,
                is_linear: decl.is_linear,
                not_send: decl.not_send,
                not_share: decl.not_share,
                scope_addr: decl.scope_addr,
                min_align: decl.min_align,
            },
        );
        Some(id)
    }

    fn flatten_closed_union_members(&self, members: &[Ty], out: &mut Vec<Ty>) {
        for &m in members {
            let cm = self.types.shallow(m);
            if let TyData::Union { members: inner, .. } = self.types.data(cm).clone() {
                self.flatten_closed_union_members(&inner, out);
            } else {
                out.push(cm);
            }
        }
    }

    pub(super) fn lower_union(
        &mut self,
        members: &[Ty],
        dedup: bool,
        span: Span,
    ) -> Option<UnionLowered> {
        let mut flat = Vec::with_capacity(members.len());
        self.flatten_closed_union_members(members, &mut flat);
        let mut keyed = Vec::with_capacity(flat.len());
        for m in flat {
            let concrete = self.lower_ty(m, span)?;
            let canon = self.module.tys.abstract_regions(concrete, &mut Vec::new());
            keyed.push((canon, concrete));
        }
        // Sort by region-erased canonical member type first so variant order is
        // identical across generic callee signatures (`Region::Param`) and
        // concrete call sites (`Region::Static`/`Region::Var`).
        keyed.sort_unstable();
        if !dedup {
            if keyed.windows(2).any(|w| w[0].1 == w[1].1) {
                self.diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    span,
                    "anonymous union contains duplicate member types",
                ));
                return None;
            }
            if keyed.len() < 2 {
                self.diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    span,
                    "anonymous union requires at least two distinct member types",
                ));
                return None;
            }
        } else {
            keyed.dedup_by_key(|p| p.1);
            if keyed.is_empty() {
                self.diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    span,
                    "anonymous union requires at least one member type",
                ));
                return None;
            }
            if keyed.len() == 1 {
                return Some(UnionLowered::Single(keyed[0].1));
            }
        }
        let member_tys: Vec<TyId> = keyed.into_iter().map(|(_, concrete)| concrete).collect();
        let mut regions = Vec::new();
        let mut template_members = Vec::with_capacity(member_tys.len());
        for &m in &member_tys {
            template_members.push(self.module.tys.abstract_regions(m, &mut regions));
        }
        let region_params = regions.len() as u32;
        let args = self.module.tys.intern_args(GenericArgs {
            tys: Vec::new(),
            regions,
        });
        // Pre-intern every substituted variant type and nested ArgsId so
        // downstream `subst_lookup`/`field_ty` calls never return `None`.
        for (&tmpl, &concrete) in template_members.iter().zip(&member_tys) {
            let inst = self.module.tys.subst(tmpl, args);
            debug_assert_eq!(inst, concrete);
        }
        if let Some(&id) = self.unions.get(&template_members) {
            return Some(UnionLowered::Adt {
                adt: id,
                args,
                member_tys,
            });
        }
        let suffix: Vec<String> = template_members.iter().map(|t| t.0.to_string()).collect();
        let name = format!("__zil_union_{}", suffix.join("_"));
        let variants = template_members
            .iter()
            .enumerate()
            .map(|(i, &ty)| VariantDef {
                name: format!("_{i}"),
                fields: vec![FieldDef {
                    name: "0".to_string(),
                    ty,
                    self_pool_field: None,
                }],
            })
            .collect();
        let id = self.module.tys.add_adt(AdtDef {
            name,
            kind: AdtKind::Enum,
            type_params: 0,
            region_params,
            variants,
            user_drop: false,
            is_linear: false,
            not_send: false,
            not_share: false,
            scope_addr: None,
            min_align: None,
        });
        self.unions.insert(template_members, id);
        Some(UnionLowered::Adt {
            adt: id,
            args,
            member_tys,
        })
    }

    /// Synthesizes or reuses an internal N-variant enum `SelectOutcome` for `SelectRace`.
    fn select_outcome_adt(&mut self, arm_tys: &[TyId]) -> AdtId {
        let key = arm_tys.to_vec();
        if let Some(&id) = self.select_outcomes.get(&key) {
            return id;
        }
        let variants = arm_tys
            .iter()
            .enumerate()
            .map(|(i, &ty)| VariantDef {
                name: format!("Arm{i}"),
                fields: vec![FieldDef {
                    name: "0".to_string(),
                    ty,
                    self_pool_field: None,
                }],
            })
            .collect();
        let name = format!("__SelectOutcome${}", self.select_outcomes.len());
        let id = self.module.tys.add_adt(AdtDef {
            name,
            kind: AdtKind::Enum,
            type_params: 0,
            region_params: 0,
            variants,
            user_drop: false,
            is_linear: false,
            not_send: false,
            not_share: false,
            scope_addr: None,
            min_align: None,
        });
        self.select_outcomes.insert(key, id);
        id
    }

    fn args_id(&mut self, args: &[Ty], span: Span) -> Option<ArgsId> {
        self.args_id_with_regions(args, &[], span)
    }

    fn args_id_with_regions(
        &mut self,
        args: &[Ty],
        regions: &[Option<u32>],
        span: Span,
    ) -> Option<ArgsId> {
        let mut tys = Vec::new();
        for a in args {
            tys.push(self.lower_ty(*a, span)?);
        }
        let regions = regions
            .iter()
            .map(|r| r.map_or(Region::Static, Region::Param))
            .collect();
        Some(self.module.tys.intern_args(GenericArgs { tys, regions }))
    }

    fn dyn_id(
        &mut self,
        tr: TraitRef,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        span: Span,
    ) -> Option<DynId> {
        let norm_args: Vec<Ty> = trait_args
            .iter()
            .map(|t| self.items.normalize_ty(*t, self.types))
            .collect();
        let mut norm_assoc: Vec<(String, Ty)> = assoc_bindings
            .iter()
            .map(|(n, t)| (n.clone(), self.items.normalize_ty(*t, self.types)))
            .collect();
        norm_assoc.sort_by(|a, b| a.0.cmp(&b.0));
        let key = DynKey {
            trait_ref: tr,
            trait_args: norm_args.clone(),
            assoc_bindings: norm_assoc.clone(),
        };
        if let Some(&id) = self.dyns.get(&key) {
            return Some(id);
        }
        if let Err(msg) = self
            .items
            .check_dyn_object_safe(tr, &norm_args, &norm_assoc, self.types)
        {
            self.diags.push(diag::error(diag::GENERIC_BOUND, span, msg));
            return None;
        }
        let decl = self.items.trait_decl(tr);
        let name = decl.name.clone();
        let tr_region_count = decl.region_params.len();
        let dispatchable_indices =
            self.items
                .dyn_dispatchable_methods(tr, &norm_args, &norm_assoc, self.types);
        let methods: Vec<_> = dispatchable_indices
            .into_iter()
            .map(|idx| decl.methods[idx].clone())
            .collect();
        let self_param = self.types.intern(TyData::SelfParam);
        let mut slots = Vec::with_capacity(methods.len());
        for m in methods {
            let receiver = m.params.first().and_then(|p| {
                if let TyData::Ref { mutable, .. } = *self.types.data(*p) {
                    Some(if mutable {
                        Mutability::Exclusive
                    } else {
                        Mutability::Shared
                    })
                } else {
                    None
                }
            });
            let recv_region = m.params.first().and_then(|p| {
                if let TyData::Ref { region, .. } = *self.types.data(*p) {
                    region
                } else {
                    None
                }
            });
            let slot_region_map: Vec<Option<u32>> = (0..tr_region_count)
                .map(|i| {
                    if recv_region == Some(i as u32) {
                        None
                    } else {
                        Some(i as u32)
                    }
                })
                .collect();
            let mut params = Vec::new();
            for p in m.params.iter().skip(1) {
                let pt = self.types.subst(*p, &norm_args);
                let pt = self.types.subst_self_assoc(pt, self_param, tr, &norm_assoc);
                let pt = self.types.subst_regions(pt, &slot_region_map);
                params.push(self.lower_ty(pt, span)?);
            }
            let rt = self.types.subst(m.result, &norm_args);
            let rt = self.types.subst_self_assoc(rt, self_param, tr, &norm_assoc);
            let rt = self.types.subst_regions(rt, &slot_region_map);
            let result = self.lower_ty(rt, span)?;
            slots.push(DynSlotSig {
                name: m.name,
                receiver,
                params,
                result,
                sync_only: m.sync_only,
                scope_contracts: m.scope_contracts,
            });
        }
        let mut ir_trait_args = Vec::with_capacity(norm_args.len());
        for &ta in &norm_args {
            ir_trait_args.push(self.lower_ty(ta, span)?);
        }
        let id = self.module.tys.add_dyn(DynDef {
            name,
            trait_args: ir_trait_args,
            slots,
        });
        self.dyns.insert(key, id);
        Some(id)
    }

    fn dyn_callable_id(
        &mut self,
        kind: zil_ir::body::ClosureKind,
        params: &[Ty],
        result: Ty,
        span: Span,
    ) -> Option<DynId> {
        let mut ir_params = Vec::with_capacity(params.len());
        for &p in params {
            let erased_p = self.types.erase_regions(p);
            ir_params.push(self.lower_ty(erased_p, span)?);
        }
        let erased_result = self.types.erase_regions(result);
        let ir_result = self.lower_ty(erased_result, span)?;
        let key = (kind, ir_params.clone(), ir_result);
        if let Some(&id) = self.dyn_callables.get(&key) {
            return Some(id);
        }
        let (name, receiver) = match kind {
            zil_ir::body::ClosureKind::Fn => ("Fn^".to_owned(), Some(Mutability::Shared)),
            zil_ir::body::ClosureKind::FnMut => ("Fn~".to_owned(), Some(Mutability::Exclusive)),
            zil_ir::body::ClosureKind::FnOnce => ("Fn".to_owned(), None),
        };
        let tuple_ty = self.module.tys.intern(TyKind::Tuple(ir_params.clone()));
        let id = self.module.tys.add_dyn(DynDef {
            name,
            trait_args: vec![tuple_ty, ir_result],
            slots: vec![DynSlotSig {
                name: "call".to_owned(),
                receiver,
                params: ir_params,
                result: ir_result,
                sync_only: false,
                scope_contracts: Vec::new(),
            }],
        });
        self.dyn_callables.insert(key, id);
        Some(id)
    }

    fn ensure_dyn_callable_impl(
        &mut self,
        kind: zil_ir::body::ClosureKind,
        params: &[Ty],
        result: Ty,
        concrete: Ty,
        span: Span,
    ) {
        let Some(dyn_id) = self.dyn_callable_id(kind, params, result, span) else {
            return;
        };
        let Some(concrete_ty) = self.lower_ty(concrete, span) else {
            return;
        };
        if self.module.dyn_impls.iter().any(|d| {
            d.dyn_id == dyn_id
                && (d.concrete_ty == concrete_ty
                    || (self.limits.share_generics
                        && self
                            .module
                            .tys
                            .same_erased_region(d.concrete_ty, concrete_ty)))
        }) {
            return;
        }
        let slot_sig = self.module.tys.dyn_def(dyn_id).slots[0].clone();
        let recv_ty = match slot_sig.receiver {
            Some(mutability) => self.module.tys.intern(TyKind::Ref {
                region: Region::Static,
                mutability,
                pointee: concrete_ty,
            }),
            None => concrete_ty,
        };
        let mut sig_params = Vec::with_capacity(1 + slot_sig.params.len());
        sig_params.push(recv_ty);
        sig_params.extend_from_slice(&slot_sig.params);
        let region_params = max_region_param_count(&self.module.tys, &sig_params, slot_sig.result);

        let mut locals = Vec::with_capacity(sig_params.len() + 1);
        locals.push(LocalDecl {
            ty: recv_ty,
            name: Some("self".to_owned()),
        });
        for (i, &pt) in slot_sig.params.iter().enumerate() {
            locals.push(LocalDecl {
                ty: pt,
                name: Some(format!("arg{i}")),
            });
        }
        let ret_local = Local(locals.len() as u32);
        locals.push(LocalDecl {
            ty: slot_sig.result,
            name: None,
        });

        let env = ParamEnv::default();
        let call_args: Vec<Operand> = (0..slot_sig.params.len())
            .map(|i| {
                let l = Local((i + 1) as u32);
                let pt = slot_sig.params[i];
                if self.module.tys.class(pt, &env) == zil_ir::body::ValueClass::Copy {
                    Operand::Copy(Place::local(l))
                } else {
                    Operand::Move(Place::local(l))
                }
            })
            .collect();

        let (callee, needs_cancel) = match self.module.tys.get(concrete_ty).cloned() {
            Some(TyKind::Closure { def, .. }) => {
                let place = if slot_sig.receiver.is_some() {
                    Place::local(Local(0)).deref()
                } else {
                    Place::local(Local(0))
                };
                let cl_kind = self
                    .module
                    .tys
                    .closure(def)
                    .map(|c| c.kind)
                    .unwrap_or(zil_ir::body::ClosureKind::FnOnce);
                let mode = match (slot_sig.receiver, cl_kind) {
                    (Some(Mutability::Shared), _) | (_, zil_ir::body::ClosureKind::Fn) => {
                        zil_ir::body::ClosureCallMode::Shared
                    }
                    (Some(Mutability::Exclusive), _) => zil_ir::body::ClosureCallMode::Mut,
                    (None, zil_ir::body::ClosureKind::FnMut) => zil_ir::body::ClosureCallMode::Mut,
                    (None, zil_ir::body::ClosureKind::FnOnce) => {
                        zil_ir::body::ClosureCallMode::Once
                    }
                };
                let cl_suspends = if let TyData::Closure { owner, id, .. } =
                    self.types.data(self.types.shallow(concrete))
                {
                    self.cl_susp
                        .get(owner.0 as usize)
                        .and_then(|v| v.get(id.0 as usize))
                        .copied()
                        .unwrap_or(false)
                } else {
                    false
                };
                (
                    Callee::Closure {
                        closure: place,
                        mode,
                    },
                    cl_suspends,
                )
            }
            Some(TyKind::FnPtr { .. }) => {
                let place = if slot_sig.receiver.is_some() {
                    Place::local(Local(0)).deref()
                } else {
                    Place::local(Local(0))
                };
                (Callee::Indirect(Operand::Copy(place)), false)
            }
            _ => return,
        };

        let mut blocks = vec![
            Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::StorageLive(ret_local),
                    span,
                }],
                terminator: Terminator::Call {
                    callee,
                    args: call_args,
                    dest: Place::local(ret_local),
                    target: BlockId(1),
                    cancel: needs_cancel.then_some(BlockId(2)),
                },
                terminator_span: span,
            },
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Return {
                    value: if self.module.tys.class(slot_sig.result, &env)
                        == zil_ir::body::ValueClass::Copy
                    {
                        Operand::Copy(Place::local(ret_local))
                    } else {
                        Operand::Move(Place::local(ret_local))
                    },
                },
                terminator_span: span,
            },
        ];
        if needs_cancel {
            blocks.push(Block {
                instructions: Vec::new(),
                terminator: Terminator::Trap(zil_ir::body::TrapKind::Cancel),
                terminator_span: span,
            });
        }

        let fn_id = FnId::from_index(self.module.functions.len());
        let fn_name = format!("__dyn_callable_{}_{}", dyn_id.0, concrete_ty.0);
        let sig = FnSig {
            type_params: 0,
            region_params,
            params: sig_params,
            result: slot_sig.result,
            role: FnRole::DynSlotImpl {
                dyn_id,
                concrete_ty,
                slot: 0,
            },
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        };
        let body = Body {
            param_count: (1 + slot_sig.params.len()) as u32,
            locals,
            captures: Vec::new(),
            closure: None,
            result: slot_sig.result,
            param_env: env,
            drop_flags: Vec::new(),
            blocks,
        };
        self.module.functions.push(Function {
            name: fn_name,
            sig,
            body,
        });
        self.source_map.functions.push(FunctionSourceMap {
            function: fn_id,
            module_path: String::new(),
            declaration: NodeId(span.start as u32),
            declaration_span: span,
            origin: zil_ir::body::FunctionOrigin::Synthesized,
            spans: Vec::new(),
            relations: Vec::new(),
        });
        self.module.dyn_impls.push(DynImpl {
            dyn_id,
            concrete_ty,
            methods: vec![fn_id],
        });
        self.rebuilt_instances += 1;
    }

    fn ensure_dyn_impl(
        &mut self,
        tr: TraitRef,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        concrete: Ty,
        span: Span,
    ) {
        let norm_args: Vec<Ty> = trait_args
            .iter()
            .map(|t| self.items.normalize_ty(*t, self.types))
            .collect();
        let mut norm_assoc: Vec<(String, Ty)> = assoc_bindings
            .iter()
            .map(|(n, t)| (n.clone(), self.items.normalize_ty(*t, self.types)))
            .collect();
        norm_assoc.sort_by(|a, b| a.0.cmp(&b.0));
        let Some(dyn_id) = self.dyn_id(tr, &norm_args, &norm_assoc, span) else {
            return;
        };
        let Some(concrete_ty) = self.lower_ty(concrete, span) else {
            return;
        };
        if self.module.dyn_impls.iter().any(|d| {
            d.dyn_id == dyn_id
                && (d.concrete_ty == concrete_ty
                    || (self.limits.share_generics
                        && self
                            .module
                            .tys
                            .same_erased_region(d.concrete_ty, concrete_ty)))
        }) {
            return;
        }
        let slot_names: Vec<String> = self
            .module
            .tys
            .dyn_def(dyn_id)
            .slots
            .iter()
            .map(|s| s.name.clone())
            .collect();
        let impls = self.items.trait_impls.clone();
        let mut matched = None;
        for imp in &impls {
            if imp.trait_ref != tr {
                continue;
            }
            let Some(impl_args) = self.items.match_impl(imp, concrete, self.types) else {
                continue;
            };
            let imp_targs: Vec<Ty> = imp
                .trait_args
                .iter()
                .map(|t| {
                    let s = self.types.subst(*t, &impl_args);
                    self.items.normalize_ty(s, self.types)
                })
                .collect();
            if imp_targs != norm_args {
                continue;
            }
            let assoc_ok = norm_assoc.iter().all(|(aname, req_ty)| {
                if let Some((_, rhs)) = imp.assoc_types.iter().find(|(n, _)| n == aname) {
                    let s = self.types.subst(*rhs, &impl_args);
                    self.items.normalize_ty(s, self.types) == *req_ty
                } else {
                    false
                }
            });
            if !assoc_ok {
                continue;
            }
            matched = Some((imp.methods.clone(), impl_args));
            break;
        }
        let Some((imp_methods, impl_args)) = matched else {
            return;
        };
        let mut methods = Vec::with_capacity(slot_names.len());
        for (slot_idx, sname) in slot_names.iter().enumerate() {
            let Some((_, fn_ref)) = imp_methods.iter().find(|(n, _)| n == sname) else {
                return;
            };
            let Some(fn_id) = self.instance_dyn_slot(
                *fn_ref,
                impl_args.clone(),
                dyn_id,
                concrete_ty,
                slot_idx as u32,
                span,
            ) else {
                return;
            };
            methods.push(fn_id);
        }
        self.module.dyn_impls.push(DynImpl {
            dyn_id,
            concrete_ty,
            methods,
        });
    }

    /// Recursively resolves `TyData::OpaqueReturn` (and nested occurrences)
    /// into their concrete monomorphized types for lowering, trait dispatch,
    /// and `for`-loop `Close` resolution.
    pub(super) fn resolve_opaque_ty(&mut self, ty: Ty) -> Ty {
        self.resolve_opaque_ty_depth(ty, 0)
    }

    fn resolve_opaque_ty_depth(&mut self, ty: Ty, depth: u32) -> Ty {
        if depth > 16 {
            return ty;
        }
        let ty = self.types.shallow(ty);
        match self.types.data(ty).clone() {
            TyData::OpaqueReturn { owner, owner_args } => {
                let resolved_args: Vec<Ty> = owner_args
                    .iter()
                    .map(|a| self.resolve_opaque_ty_depth(*a, depth + 1))
                    .collect();
                if let Some(concrete) = self.ensure_thir(owner).and_then(|t| t.opaque_return_ty) {
                    let sub = self.types.subst(concrete, &resolved_args);
                    self.resolve_opaque_ty_depth(sub, depth + 1)
                } else {
                    ty
                }
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let p = self.resolve_opaque_ty_depth(pointee, depth + 1);
                if p == pointee {
                    ty
                } else {
                    self.types.intern(TyData::Ref {
                        region,
                        mutable,
                        pointee: p,
                    })
                }
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let p = self.resolve_opaque_ty_depth(pointee, depth + 1);
                if p == pointee {
                    ty
                } else {
                    self.types.intern(TyData::ScopePtr {
                        scope,
                        addr,
                        pointee: p,
                    })
                }
            }
            TyData::RawPtr { write, pointee } => {
                let p = self.resolve_opaque_ty_depth(pointee, depth + 1);
                if p == pointee {
                    ty
                } else {
                    self.types.intern(TyData::RawPtr { write, pointee: p })
                }
            }
            TyData::Tuple(elems) => {
                let next: Vec<Ty> = elems
                    .iter()
                    .map(|e| self.resolve_opaque_ty_depth(*e, depth + 1))
                    .collect();
                if next == elems {
                    ty
                } else {
                    self.types.intern(TyData::Tuple(next))
                }
            }
            TyData::Union {
                members: elems,
                dedup,
            } => {
                let next: Vec<Ty> = elems
                    .iter()
                    .map(|e| self.resolve_opaque_ty_depth(*e, depth + 1))
                    .collect();
                if next == elems {
                    ty
                } else {
                    self.types.intern(TyData::Union {
                        members: next,
                        dedup,
                    })
                }
            }
            TyData::Array { element, length } => {
                let e = self.resolve_opaque_ty_depth(element, depth + 1);
                if e == element {
                    ty
                } else {
                    self.types.intern(TyData::Array { element: e, length })
                }
            }
            TyData::Slice(element) => {
                let e = self.resolve_opaque_ty_depth(element, depth + 1);
                if e == element {
                    ty
                } else {
                    self.types.intern(TyData::Slice(e))
                }
            }
            TyData::ErrorUnion { ok, err } => {
                let o = self.resolve_opaque_ty_depth(ok, depth + 1);
                let e = self.resolve_opaque_ty_depth(err, depth + 1);
                if o == ok && e == err {
                    ty
                } else {
                    self.types.intern(TyData::ErrorUnion { ok: o, err: e })
                }
            }
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let next: Vec<Ty> = args
                    .iter()
                    .map(|a| self.resolve_opaque_ty_depth(*a, depth + 1))
                    .collect();
                if next == args {
                    ty
                } else {
                    self.types.intern(TyData::Adt {
                        adt,
                        args: next,
                        regions,
                        scope_addrs,
                    })
                }
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Opaque(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => ty,
        }
    }

    /// Interns a typeck type. Declaration parameters map to `TyKind::Param`;
    /// instance bodies only ever pass closed types.
    pub fn lower_ty(&mut self, ty: Ty, span: Span) -> Option<TyId> {
        let ty = self.items.normalize_ty(ty, self.types);
        let kind = match self.types.data(ty).clone() {
            TyData::Unit => TyKind::Unit,
            TyData::Type => {
                if self.is_ct_eval {
                    TyKind::Int(IntTy::U32)
                } else {
                    self.diags
                        .push(diag::unsupported("runtime Type value", span));
                    return None;
                }
            }
            TyData::Bool => TyKind::Bool,
            TyData::Never => TyKind::Never,
            TyData::Int(i) => TyKind::Int(i),
            TyData::Float(f) => TyKind::Float(f),
            TyData::Param(i) => TyKind::Param(i),
            TyData::Tuple(items) => {
                let mut out = Vec::new();
                for i in items {
                    out.push(self.lower_ty(i, span)?);
                }
                TyKind::Tuple(out)
            }
            TyData::Array { element, length } => TyKind::Array {
                element: self.lower_ty(element, span)?,
                length,
            },
            TyData::Slice(element) => TyKind::Slice(self.lower_ty(element, span)?),
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let resolved_addrs: Vec<ScopeAddr> = scope_addrs
                    .iter()
                    .map(|s| resolve_scope_addr_spec(*s, &[]))
                    .collect();
                let adt = self.adt_id_for_scoped(adt, &args, &resolved_addrs, span)?;
                let args = self.args_id_with_regions(&args, &regions, span)?;
                TyKind::Adt { adt, args }
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => TyKind::Ref {
                region: region.map(Region::Param).unwrap_or(Region::Static),
                mutability: if mutable {
                    Mutability::Exclusive
                } else {
                    Mutability::Shared
                },
                pointee: self.lower_ty(pointee, span)?,
            },
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => TyKind::ScopePtr {
                region: scope.map(Region::Param).unwrap_or(Region::Static),
                addr: resolve_scope_addr_spec(addr, &[]),
                pointee: self.lower_ty(pointee, span)?,
            },
            TyData::RawPtr { write, pointee } => TyKind::RawPtr {
                write,
                pointee: self.lower_ty(pointee, span)?,
            },
            TyData::Opaque(OpaqueKind::ForeignHandle) => TyKind::Opaque(OpaqueTy::ForeignHandle),
            TyData::Opaque(OpaqueKind::CVoid) => TyKind::Opaque(OpaqueTy::CVoid),
            TyData::Opaque(OpaqueKind::Mutex(payload)) => TyKind::Opaque(OpaqueTy::Mutex {
                payload: self.lower_ty(payload, span)?,
            }),
            TyData::Opaque(OpaqueKind::MutexGuard(payload)) => {
                TyKind::Opaque(OpaqueTy::MutexGuard {
                    payload: self.lower_ty(payload, span)?,
                    region: Region::Static,
                })
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                let mut ps = Vec::with_capacity(params.len());
                for p in params {
                    ps.push(self.lower_ty(p, span)?);
                }
                TyKind::Opaque(OpaqueTy::ForeignCallback {
                    params: ps,
                    result: self.lower_ty(result, span)?,
                })
            }
            TyData::Opaque(OpaqueKind::SyncCell(k)) => TyKind::Opaque(OpaqueTy::SyncCell(k)),
            TyData::Opaque(OpaqueKind::ScopeArena(addr)) => TyKind::Opaque(OpaqueTy::ScopeArena {
                addr: resolve_scope_addr_spec(addr, &[]),
            }),
            TyData::Opaque(OpaqueKind::Pool(elem)) => TyKind::Opaque(OpaqueTy::Pool {
                element: self.lower_ty(elem, span)?,
            }),
            TyData::Opaque(OpaqueKind::Vec(elem)) => TyKind::Opaque(OpaqueTy::Vec {
                element: self.lower_ty(elem, span)?,
            }),
            TyData::Opaque(OpaqueKind::VecIntoIter(elem)) => {
                TyKind::Opaque(OpaqueTy::VecIntoIter {
                    element: self.lower_ty(elem, span)?,
                })
            }
            TyData::Opaque(OpaqueKind::Cell(elem)) => TyKind::Opaque(OpaqueTy::Cell {
                inner: self.lower_ty(elem, span)?,
            }),
            TyData::Opaque(OpaqueKind::PoolKey(scope)) => TyKind::Opaque(OpaqueTy::PoolKey {
                region: scope.map(Region::Param).unwrap_or(Region::Static),
            }),
            TyData::Opaque(OpaqueKind::AsyncTaskScope(scope)) => {
                TyKind::Opaque(OpaqueTy::AsyncTaskScope {
                    region: scope.map(Region::Param).unwrap_or(Region::Static),
                })
            }
            TyData::Opaque(OpaqueKind::AsyncTask { region, result }) => {
                TyKind::Opaque(OpaqueTy::AsyncTask {
                    region: region.map(Region::Param).unwrap_or(Region::Static),
                    result: self.lower_ty(result, span)?,
                })
            }
            TyData::Opaque(OpaqueKind::AsyncTaskGroup) => TyKind::Opaque(OpaqueTy::AsyncTaskGroup),
            TyData::Opaque(OpaqueKind::AsyncTaskReservation { region, result, .. }) => {
                TyKind::Opaque(OpaqueTy::AsyncTaskReservation {
                    region: region.map(Region::Param).unwrap_or(Region::Static),
                    result: self.lower_ty(result, span)?,
                })
            }
            TyData::Union { members, dedup } => match self.lower_union(&members, dedup, span)? {
                UnionLowered::Single(single) => return Some(single),
                UnionLowered::Adt { adt, args, .. } => TyKind::Adt { adt, args },
            },
            TyData::ErrorUnion { ok, err } => TyKind::ErrorUnion {
                ok: self.lower_ty(ok, span)?,
                err: self.lower_ty(err, span)?,
            },
            TyData::FnPtr { params, result, .. } => {
                let mut ps = Vec::with_capacity(params.len());
                for p in params {
                    ps.push(self.lower_ty(p, span)?);
                }
                TyKind::FnPtr {
                    params: ps,
                    result: self.lower_ty(result, span)?,
                }
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                params,
                result,
                ..
            } => {
                let (sa, seq) = if !owner_scope_addrs.is_empty() || !owner_scope_eq.is_empty() {
                    (owner_scope_addrs, owner_scope_eq)
                } else {
                    match &self.active_scope_ctx {
                        Some((act_owner, sa, seq)) if *act_owner == owner => {
                            (sa.clone(), seq.clone())
                        }
                        _ => (Vec::new(), Vec::new()),
                    }
                };
                let def =
                    self.ensure_closure_scoped(owner, owner_args.clone(), &sa, &seq, id, span)?;
                let owner_region_count = self.items.func(owner).region_params.len();
                let mut cl_regions: Vec<Option<u32>> = Vec::new();
                if owner_region_count > 0
                    && let Some(thir) = self.ensure_thir(owner)
                    && let Some(c) = thir.closures.get(id.0 as usize)
                {
                    let addr_len = owner_region_count.max(sa.len());
                    let addr_specs: Vec<ScopeAddrSpec> = (0..addr_len)
                        .map(|i| {
                            ScopeAddrSpec::Concrete(sa.get(i).copied().unwrap_or(ScopeAddr::Native))
                        })
                        .collect();
                    let mut bindings: Vec<Option<Option<u32>>> = vec![None; owner_region_count];
                    for (&cp, &ap) in c.param_tys.iter().zip(params.iter()) {
                        let mut cp_sub = self.types.subst(cp, &owner_args);
                        if !addr_specs.is_empty() {
                            cp_sub = self.types.subst_scope_addrs(cp_sub, &addr_specs);
                        }
                        self.types
                            .collect_region_bindings(cp_sub, ap, &mut bindings);
                    }
                    let mut cr_sub = self.types.subst(c.result, &owner_args);
                    if !addr_specs.is_empty() {
                        cr_sub = self.types.subst_scope_addrs(cr_sub, &addr_specs);
                    }
                    self.types
                        .collect_region_bindings(cr_sub, result, &mut bindings);
                    let has_non_identity = bindings
                        .iter()
                        .enumerate()
                        .any(|(i, b)| matches!(b, Some(Some(dst)) if *dst != i as u32));
                    if has_non_identity {
                        let mut used_dst: HashSet<u32> = HashSet::new();
                        let mut mapped: Vec<Option<u32>> = vec![None; owner_region_count];
                        for (i, b) in bindings.iter().enumerate() {
                            if let Some(Some(dst)) = b {
                                mapped[i] = Some(*dst);
                                used_dst.insert(*dst);
                            }
                        }
                        let mut next_free: u32 = 0;
                        for (i, slot) in mapped.iter_mut().enumerate() {
                            if slot.is_none() {
                                if !used_dst.contains(&(i as u32)) {
                                    *slot = Some(i as u32);
                                    used_dst.insert(i as u32);
                                } else {
                                    while used_dst.contains(&next_free) {
                                        next_free = next_free.saturating_add(1);
                                    }
                                    *slot = Some(next_free);
                                    used_dst.insert(next_free);
                                    next_free = next_free.saturating_add(1);
                                }
                            }
                        }
                        cl_regions = mapped;
                    }
                }
                let args = if cl_regions.is_empty() {
                    self.args_id(&[], span)?
                } else {
                    self.args_id_with_regions(&[], &cl_regions, span)?
                };
                TyKind::Closure { def, args }
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                ..
            } => {
                let cid = self.ensure_thir(owner).and_then(|t| t.opaque_return)?;
                let (sa, seq) = if !owner_scope_addrs.is_empty() || !owner_scope_eq.is_empty() {
                    (owner_scope_addrs, owner_scope_eq)
                } else {
                    match &self.active_scope_ctx {
                        Some((act_owner, sa, seq)) if *act_owner == owner => {
                            (sa.clone(), seq.clone())
                        }
                        _ => (Vec::new(), Vec::new()),
                    }
                };
                let def = self.ensure_closure_scoped(owner, owner_args, &sa, &seq, cid, span)?;
                let args = self.args_id(&[], span)?;
                TyKind::Closure { def, args }
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let concrete = self.ensure_thir(owner).and_then(|t| t.opaque_return_ty)?;
                let resolved = self.types.subst(concrete, &owner_args);
                let resolved = self.resolve_opaque_ty(resolved);
                if matches!(
                    self.types.data(self.types.shallow(resolved)),
                    TyData::OpaqueReturn { .. }
                ) {
                    return None;
                }
                return self.lower_ty(resolved, span);
            }
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let def = self.dyn_id(trait_ref, &trait_args, &assoc_bindings, span)?;
                let regions = trait_regions
                    .into_iter()
                    .map(|r| r.map_or(Region::Static, Region::Param))
                    .collect();
                TyKind::Dyn { def, regions }
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let def = self.dyn_callable_id(kind, &params, result, span)?;
                let mut regions = Vec::new();
                for &p in &params {
                    if let Some(ir_p) = self.lower_ty(p, span) {
                        for r in self.module.tys.regions_in(ir_p) {
                            let rp = Region::Param(r);
                            if !regions.contains(&rp) {
                                regions.push(rp);
                            }
                        }
                    }
                }
                if let Some(ir_r) = self.lower_ty(result, span) {
                    for r in self.module.tys.regions_in(ir_r) {
                        let rp = Region::Param(r);
                        if !regions.contains(&rp) {
                            regions.push(rp);
                        }
                    }
                }
                TyKind::Dyn { def, regions }
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let def = self.dyn_id(trait_ref, &trait_args, &assoc_bindings, span)?;
                let regions = trait_regions
                    .into_iter()
                    .map(|r| r.map_or(Region::Static, Region::Param))
                    .collect();
                let context = match context {
                    Some(c) => Some(self.lower_ty(c, span)?),
                    None => None,
                };
                TyKind::BoxDyn {
                    def,
                    regions,
                    context,
                }
            }
            TyData::ConstU32(_) => TyKind::Unit,
            TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::Var(_)
            | TyData::Error => {
                self.diags.push(diag::error(
                    diag::TYPE_INFERENCE,
                    span,
                    "internal: an unresolved type reached lowering",
                ));
                return None;
            }
        };
        let id = self.module.tys.intern(kind);
        self.ensure_instance(id);
        Some(id)
    }

    /// Interns the substituted field types of every nominal instance
    /// reachable from `ty`, so that consumers can look them up.
    fn ensure_instance(&mut self, ty: TyId) {
        if !self.ensured.insert(ty) {
            return;
        }
        match self.module.tys.kind(ty).clone() {
            TyKind::Adt { adt, args } => {
                let declared: Vec<TyId> = self
                    .module
                    .tys
                    .adt(adt)
                    .variants
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect();
                for d in declared {
                    let t = self.module.tys.subst(d, args);
                    self.ensure_instance(t);
                }
            }
            TyKind::Tuple(items) => items.into_iter().for_each(|t| self.ensure_instance(t)),
            TyKind::Array { element, .. }
            | TyKind::Slice(element)
            | TyKind::Ref {
                pointee: element, ..
            }
            | TyKind::ScopePtr {
                pointee: element, ..
            }
            | TyKind::RawPtr {
                pointee: element, ..
            } => self.ensure_instance(element),
            TyKind::ErrorUnion { ok, err } => {
                self.ensure_instance(ok);
                self.ensure_instance(err);
            }
            TyKind::Opaque(OpaqueTy::Pool { element }) => self.ensure_instance(element),
            TyKind::Closure { def, args } => {
                let has_args = self
                    .module
                    .tys
                    .get_args(args)
                    .is_some_and(|ga| !ga.tys.is_empty() || !ga.regions.is_empty());
                if has_args && let Some(c) = self.module.tys.closure(def).cloned() {
                    for d in c
                        .captures
                        .into_iter()
                        .chain(c.params)
                        .chain(std::iter::once(c.result))
                    {
                        let t = self.module.tys.subst(d, args);
                        self.ensure_instance(t);
                    }
                }
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => {}
        }
    }
}

// ---- function builder -------------------------------------------------------

#[derive(Clone)]
pub(super) struct ForClosePlan {
    pub(super) close_fn: FnRef,
    pub(super) args: Vec<Ty>,
    pub(super) scope_addrs: Vec<ScopeAddrSpec>,
}

#[derive(Clone)]
enum FrameCleanup {
    Local(Local),
    Defer(Expr),
    UnsafeExit,
    SyncExit,
    SerialExit(Local),
    MergeRollback {
        target: ScopeTarget,
        lane_local: Local,
        addr: ScopeAddr,
    },
    ForClose {
        iter_local: Local,
        plan: ForClosePlan,
    },
    /// Drops and ends storage for the frame's `AsyncTaskScope` AFTER its tasks have completed
    /// and all other locals of the frame have been dropped.
    TaskScopeDrop(Local),
}

struct Frame {
    /// Optional structured-concurrency task scope owned by this lexical frame (`zil_async.md §5.1`).
    /// Waited (or cancelled+waited on failure/cancel exit) BEFORE dropping any locals in this frame.
    task_scope: Option<Local>,
    /// User bindings and `defer` blocks declared in this lexical scope, in declaration order.
    cleanups: Vec<FrameCleanup>,
    /// Compiler temporaries needing cleanup created in this scope (no StorageLive/Dead).
    temps: Vec<Local>,
}

#[derive(Clone)]
struct LoopFrame {
    break_to: BlockId,
    continue_to: Option<BlockId>,
    dest: Option<Place>,
    depth: usize,
}

/// One row of the match decision tree.
#[derive(Clone)]
struct Row<'t> {
    cols: Vec<(Place, &'t Pat)>,
    bindings: Vec<(Local, Place, Option<Mutability>)>,
    arm: usize,
}

struct Builder<'m, 'c, 'a, 'e> {
    mono: &'m mut Mono<'c, 'a, 'e>,
    owner_fn: FnRef,
    subst: Vec<Ty>,
    scope_addrs: Vec<ScopeAddr>,
    scope_eq: Vec<u32>,
    param_scope_arenas: HashMap<u32, Local>,
    param_task_scopes: HashMap<u32, Local>,
    locals: Vec<LocalDecl>,
    blocks: Vec<Block>,
    cur: BlockId,
    map: Vec<Option<Local>>,
    frames: Vec<Frame>,
    loops: Vec<LoopFrame>,
    ret: Option<Local>,
    sig: FnSig,
    locals_info: Vec<LocalInfo>,
    param_locals: Vec<Local>,
    captures: Vec<TyId>,
    closure_id: Option<ClosureId>,
    auto_drops: HashSet<(BlockId, usize)>,
    eval_relations: Vec<SourceRelation>,
    failed: bool,
    reported_exhaustive: bool,
    in_defer_unwind: bool,
}

fn compact_closure_arena_regions(
    owner_region_count: u32,
    scope_addrs: &[ScopeAddr],
) -> Vec<(u32, ScopeAddr)> {
    let mut out = Vec::new();
    for r_idx in 0..owner_region_count {
        let addr = scope_addrs
            .get(r_idx as usize)
            .copied()
            .unwrap_or(ScopeAddr::Native);
        if addr != ScopeAddr::Native {
            out.push((r_idx, addr));
        }
    }
    out
}
