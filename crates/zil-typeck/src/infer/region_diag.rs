//! Scope/region mismatch analysis, provenance labels, notes, and safe signature
//! suggestions for `E-TYPE-MISMATCH` diagnostics.

use std::collections::HashSet;

use super::*;
use crate::ty_fmt::{RegionFmtCtx, format_ty_with_regions};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeArgFact {
    /// Bound to enclosing function/impl region parameter `r_idx`.
    Param(u32),
    /// Unbound / wildcard / local-native scope (`@_`).
    UnboundNative,
    /// Concrete compact scope addressing (`:u32` / `:u16`).
    Compact {
        region: Option<u32>,
        addr: ScopeAddr,
    },
    /// Still-unconstrained scope addressing variable.
    Unconstrained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionConflict {
    found: ScopeArgFact,
    expected: ScopeArgFact,
    adt: Option<AdtRef>,
}

/// Analyzed scope/region mismatch between a `found` and `expected` type pair.
pub(super) struct RegionMismatchInfo {
    pub(super) got_str: String,
    pub(super) exp_str: String,
    region_names: Vec<String>,
    conflicts: Vec<RegionConflict>,
}

fn scope_arg_fact(types: &Types, reg: Option<u32>, addr: Option<ScopeAddrSpec>) -> ScopeArgFact {
    let resolved = addr.map(|s| types.shallow_scope_addr(s));
    match (reg, resolved) {
        (r, Some(ScopeAddrSpec::Concrete(a @ (ScopeAddr::U32 | ScopeAddr::U16)))) => {
            ScopeArgFact::Compact { region: r, addr: a }
        }
        (Some(r), _) => ScopeArgFact::Param(r),
        (None, Some(ScopeAddrSpec::Param(r))) => ScopeArgFact::Param(r),
        (None, Some(ScopeAddrSpec::Var(_))) => ScopeArgFact::Unconstrained,
        (None, Some(ScopeAddrSpec::Concrete(ScopeAddr::Native)) | None) => {
            ScopeArgFact::UnboundNative
        }
    }
}

fn slot_conflicts(
    types: &Types,
    g_reg: Option<u32>,
    g_addr: ScopeAddrSpec,
    e_reg: Option<u32>,
    e_addr: ScopeAddrSpec,
) -> bool {
    let region_diff = matches!((g_reg, e_reg), (Some(a), Some(b)) if a != b);
    let ag = types.shallow_scope_addr(g_addr);
    let ae = types.shallow_scope_addr(e_addr);
    let addr_diff =
        !matches!(ag, ScopeAddrSpec::Var(_)) && !matches!(ae, ScopeAddrSpec::Var(_)) && ag != ae;
    region_diff || addr_diff
}

fn collect_region_conflicts(
    types: &Types,
    got: Ty,
    exp: Ty,
    out: &mut Vec<RegionConflict>,
    depth: usize,
) -> bool {
    if depth > 24 {
        return true;
    }
    let g = types.shallow(got);
    let e = types.shallow(exp);
    if g == e {
        return true;
    }
    let d = depth + 1;
    match (types.data(g), types.data(e)) {
        (TyData::Error, _) | (_, TyData::Error) | (TyData::Var(_), _) | (_, TyData::Var(_)) => true,
        (
            TyData::Adt {
                adt: x,
                args: xa,
                regions: rx,
                scope_addrs: sx,
            },
            TyData::Adt {
                adt: y,
                args: ya,
                regions: ry,
                scope_addrs: sy,
            },
        ) if x == y && xa.len() == ya.len() => {
            let n = rx.len().max(ry.len()).max(sx.len()).max(sy.len());
            for i in 0..n {
                let rg = rx.get(i).copied().flatten();
                let re = ry.get(i).copied().flatten();
                let ag = sx.get(i).copied().unwrap_or(ScopeAddrSpec::NATIVE);
                let ae = sy.get(i).copied().unwrap_or(ScopeAddrSpec::NATIVE);
                if slot_conflicts(types, rg, ag, re, ae) {
                    out.push(RegionConflict {
                        found: scope_arg_fact(types, rg, Some(ag)),
                        expected: scope_arg_fact(types, re, Some(ae)),
                        adt: Some(*x),
                    });
                }
            }
            let mut same_shape = true;
            for (&a, &b) in xa.iter().zip(ya) {
                same_shape &= collect_region_conflicts(types, a, b, out, d);
            }
            same_shape
        }
        (
            TyData::ScopePtr {
                scope: s1,
                addr: a1,
                pointee: p1,
            },
            TyData::ScopePtr {
                scope: s2,
                addr: a2,
                pointee: p2,
            },
        ) => {
            if slot_conflicts(types, *s1, *a1, *s2, *a2) {
                out.push(RegionConflict {
                    found: scope_arg_fact(types, *s1, Some(*a1)),
                    expected: scope_arg_fact(types, *s2, Some(*a2)),
                    adt: None,
                });
            }
            collect_region_conflicts(types, *p1, *p2, out, d)
        }
        (
            TyData::Ref {
                region: r1,
                mutable: m1,
                pointee: p1,
            },
            TyData::Ref {
                region: r2,
                mutable: m2,
                pointee: p2,
            },
        ) if m1 == m2 => {
            if let (Some(a), Some(b)) = (*r1, *r2)
                && a != b
            {
                out.push(RegionConflict {
                    found: ScopeArgFact::Param(a),
                    expected: ScopeArgFact::Param(b),
                    adt: None,
                });
            }
            collect_region_conflicts(types, *p1, *p2, out, d)
        }
        (
            TyData::Dyn {
                trait_ref: t1,
                trait_args: a1,
                trait_regions: r1,
                assoc_bindings: b1,
            },
            TyData::Dyn {
                trait_ref: t2,
                trait_args: a2,
                trait_regions: r2,
                assoc_bindings: b2,
            },
        ) if t1 == t2 && a1.len() == a2.len() && b1.len() == b2.len() => {
            for (rg, re) in r1.iter().zip(r2) {
                if let (Some(a), Some(b)) = (*rg, *re)
                    && a != b
                {
                    out.push(RegionConflict {
                        found: ScopeArgFact::Param(a),
                        expected: ScopeArgFact::Param(b),
                        adt: None,
                    });
                }
            }
            let mut same_shape = true;
            for (&x, &y) in a1.iter().zip(a2) {
                same_shape &= collect_region_conflicts(types, x, y, out, d);
            }
            for ((n1, x), (n2, y)) in b1.iter().zip(b2) {
                if n1 != n2 {
                    same_shape = false;
                } else {
                    same_shape &= collect_region_conflicts(types, *x, *y, out, d);
                }
            }
            same_shape
        }
        (
            TyData::BoxDyn {
                trait_ref: t1,
                trait_args: a1,
                trait_regions: r1,
                assoc_bindings: b1,
                context: c1,
            },
            TyData::BoxDyn {
                trait_ref: t2,
                trait_args: a2,
                trait_regions: r2,
                assoc_bindings: b2,
                context: c2,
            },
        ) if t1 == t2 && a1.len() == a2.len() && b1.len() == b2.len() => {
            for (rg, re) in r1.iter().zip(r2) {
                if let (Some(a), Some(b)) = (*rg, *re)
                    && a != b
                {
                    out.push(RegionConflict {
                        found: ScopeArgFact::Param(a),
                        expected: ScopeArgFact::Param(b),
                        adt: None,
                    });
                }
            }
            let mut same_shape = true;
            for (&x, &y) in a1.iter().zip(a2) {
                same_shape &= collect_region_conflicts(types, x, y, out, d);
            }
            for ((n1, x), (n2, y)) in b1.iter().zip(b2) {
                if n1 != n2 {
                    same_shape = false;
                } else {
                    same_shape &= collect_region_conflicts(types, *x, *y, out, d);
                }
            }
            match (c1, c2) {
                (None, None) => {}
                (Some(x), Some(y)) => same_shape &= collect_region_conflicts(types, *x, *y, out, d),
                _ => same_shape = false,
            }
            same_shape
        }
        (TyData::Opaque(o1), TyData::Opaque(o2)) => match (o1, o2) {
            (OpaqueKind::PoolKey(r1), OpaqueKind::PoolKey(r2))
            | (OpaqueKind::AsyncTaskScope(r1), OpaqueKind::AsyncTaskScope(r2)) => {
                if let (Some(a), Some(b)) = (*r1, *r2)
                    && a != b
                {
                    out.push(RegionConflict {
                        found: ScopeArgFact::Param(a),
                        expected: ScopeArgFact::Param(b),
                        adt: None,
                    });
                }
                true
            }
            (
                OpaqueKind::AsyncTask {
                    region: r1,
                    result: res1,
                },
                OpaqueKind::AsyncTask {
                    region: r2,
                    result: res2,
                },
            ) => {
                if let (Some(a), Some(b)) = (*r1, *r2)
                    && a != b
                {
                    out.push(RegionConflict {
                        found: ScopeArgFact::Param(a),
                        expected: ScopeArgFact::Param(b),
                        adt: None,
                    });
                }
                collect_region_conflicts(types, *res1, *res2, out, d)
            }
            (OpaqueKind::ScopeArena(a1), OpaqueKind::ScopeArena(a2)) => {
                if slot_conflicts(types, None, *a1, None, *a2) {
                    out.push(RegionConflict {
                        found: scope_arg_fact(types, None, Some(*a1)),
                        expected: scope_arg_fact(types, None, Some(*a2)),
                        adt: None,
                    });
                }
                true
            }
            (OpaqueKind::Mutex(x), OpaqueKind::Mutex(y))
            | (OpaqueKind::MutexGuard(x), OpaqueKind::MutexGuard(y))
            | (OpaqueKind::Pool(x), OpaqueKind::Pool(y))
            | (OpaqueKind::Vec(x), OpaqueKind::Vec(y))
            | (OpaqueKind::VecIntoIter(x), OpaqueKind::VecIntoIter(y))
            | (OpaqueKind::Cell(x), OpaqueKind::Cell(y)) => {
                collect_region_conflicts(types, *x, *y, out, d)
            }
            (
                OpaqueKind::ForeignCallback {
                    params: p1,
                    result: res1,
                },
                OpaqueKind::ForeignCallback {
                    params: p2,
                    result: res2,
                },
            ) if p1.len() == p2.len() => {
                let mut same = true;
                for (&x, &y) in p1.iter().zip(p2) {
                    same &= collect_region_conflicts(types, x, y, out, d);
                }
                same & collect_region_conflicts(types, *res1, *res2, out, d)
            }
            _ => o1 == o2,
        },
        (TyData::Tuple(xs), TyData::Tuple(ys)) if xs.len() == ys.len() => {
            let mut same = true;
            for (&x, &y) in xs.iter().zip(ys) {
                same &= collect_region_conflicts(types, x, y, out, d);
            }
            same
        }
        (
            TyData::Array {
                element: x,
                length: n,
            },
            TyData::Array {
                element: y,
                length: m,
            },
        ) if n == m => collect_region_conflicts(types, *x, *y, out, d),
        (
            TyData::ArrayConst {
                element: x,
                length: l1,
            },
            TyData::ArrayConst {
                element: y,
                length: l2,
            },
        ) => {
            let a = collect_region_conflicts(types, *x, *y, out, d);
            let b = collect_region_conflicts(types, *l1, *l2, out, d);
            a && b
        }
        (
            TyData::ArrayConst {
                element: x,
                length: l,
            },
            TyData::Array {
                element: y,
                length: m,
            },
        )
        | (
            TyData::Array {
                element: y,
                length: m,
            },
            TyData::ArrayConst {
                element: x,
                length: l,
            },
        ) => {
            let len_ok = matches!(
                types.data(types.shallow(*l)),
                TyData::Var(_) | TyData::ConstU32(_)
            ) && !matches!(types.data(types.shallow(*l)), TyData::ConstU32(k) if *k != *m);
            len_ok && collect_region_conflicts(types, *x, *y, out, d)
        }
        (TyData::Slice(x), TyData::Slice(y)) => collect_region_conflicts(types, *x, *y, out, d),
        (
            TyData::RawPtr {
                write: w1,
                pointee: p1,
            },
            TyData::RawPtr {
                write: w2,
                pointee: p2,
            },
        ) if w1 == w2 => collect_region_conflicts(types, *p1, *p2, out, d),
        (TyData::ErrorUnion { ok: o1, err: e1 }, TyData::ErrorUnion { ok: o2, err: e2 }) => {
            let a = collect_region_conflicts(types, *o1, *o2, out, d);
            let b = collect_region_conflicts(types, *e1, *e2, out, d);
            a && b
        }
        (
            TyData::FnPtr {
                params: p1,
                result: r1,
                requires_trust: t1,
                sync_only: s1,
            },
            TyData::FnPtr {
                params: p2,
                result: r2,
                requires_trust: t2,
                sync_only: s2,
            },
        ) if p1.len() == p2.len() && t1 == t2 && s1 == s2 => {
            let mut same = true;
            for (&x, &y) in p1.iter().zip(p2) {
                same &= collect_region_conflicts(types, x, y, out, d);
            }
            same & collect_region_conflicts(types, *r1, *r2, out, d)
        }
        (TyData::Union { members: xs, .. }, TyData::Union { members: ys, .. })
            if xs.len() == ys.len() =>
        {
            let mut same = true;
            for (&x, &y) in xs.iter().zip(ys) {
                same &= collect_region_conflicts(types, x, y, out, d);
            }
            same
        }
        (
            TyData::Assoc {
                base: b1,
                trait_ref: t1,
                name: n1,
            },
            TyData::Assoc {
                base: b2,
                trait_ref: t2,
                name: n2,
            },
        ) if n1 == n2 && (t1 == t2 || t1.is_none() || t2.is_none()) => {
            collect_region_conflicts(types, *b1, *b2, out, d)
        }
        _ => false,
    }
}

fn ty_mentions_region(types: &Types, ty: Ty, r_idx: u32, depth: usize) -> bool {
    if depth > 24 {
        return false;
    }
    let t = types.shallow(ty);
    let d = depth + 1;
    match types.data(t) {
        TyData::Adt {
            args,
            regions,
            scope_addrs,
            ..
        } => {
            regions.contains(&Some(r_idx))
                || scope_addrs
                    .iter()
                    .any(|s| types.shallow_scope_addr(*s) == ScopeAddrSpec::Param(r_idx))
                || args.iter().any(|a| ty_mentions_region(types, *a, r_idx, d))
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            *scope == Some(r_idx)
                || types.shallow_scope_addr(*addr) == ScopeAddrSpec::Param(r_idx)
                || ty_mentions_region(types, *pointee, r_idx, d)
        }
        TyData::Ref {
            region, pointee, ..
        } => *region == Some(r_idx) || ty_mentions_region(types, *pointee, r_idx, d),
        TyData::Dyn {
            trait_args,
            trait_regions,
            assoc_bindings,
            ..
        }
        | TyData::BoxDyn {
            trait_args,
            trait_regions,
            assoc_bindings,
            ..
        } => {
            trait_regions.contains(&Some(r_idx))
                || trait_args
                    .iter()
                    .any(|a| ty_mentions_region(types, *a, r_idx, d))
                || assoc_bindings
                    .iter()
                    .any(|(_, a)| ty_mentions_region(types, *a, r_idx, d))
        }
        TyData::Opaque(ok) => match ok {
            OpaqueKind::PoolKey(r) | OpaqueKind::AsyncTaskScope(r) => *r == Some(r_idx),
            OpaqueKind::AsyncTask { region, result }
            | OpaqueKind::AsyncTaskReservation { region, result, .. } => {
                *region == Some(r_idx) || ty_mentions_region(types, *result, r_idx, d)
            }
            OpaqueKind::ScopeArena(addr) => {
                types.shallow_scope_addr(*addr) == ScopeAddrSpec::Param(r_idx)
            }
            OpaqueKind::Mutex(x)
            | OpaqueKind::MutexGuard(x)
            | OpaqueKind::Pool(x)
            | OpaqueKind::Cell(x)
            | OpaqueKind::Vec(x)
            | OpaqueKind::VecIntoIter(x) => ty_mentions_region(types, *x, r_idx, d),
            OpaqueKind::ForeignCallback { params, result } => {
                params
                    .iter()
                    .any(|p| ty_mentions_region(types, *p, r_idx, d))
                    || ty_mentions_region(types, *result, r_idx, d)
            }
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::AsyncTaskGroup => false,
        },
        TyData::Tuple(xs) | TyData::Union { members: xs, .. } => {
            xs.iter().any(|x| ty_mentions_region(types, *x, r_idx, d))
        }
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element)
        | TyData::RawPtr {
            pointee: element, ..
        }
        | TyData::Assoc { base: element, .. } => ty_mentions_region(types, *element, r_idx, d),
        TyData::ErrorUnion { ok, err } => {
            ty_mentions_region(types, *ok, r_idx, d) || ty_mentions_region(types, *err, r_idx, d)
        }
        TyData::FnPtr { params, result, .. }
        | TyData::Closure { params, result, .. }
        | TyData::ImplCallable { params, result, .. }
        | TyData::DynCallable { params, result, .. } => {
            params
                .iter()
                .any(|p| ty_mentions_region(types, *p, r_idx, d))
                || ty_mentions_region(types, *result, r_idx, d)
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::OpaqueReturn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

fn params_referencing_region(decl: &FnDecl<'_>, types: &Types, r_idx: u32) -> Vec<usize> {
    decl.params
        .iter()
        .enumerate()
        .filter_map(|(i, p)| ty_mentions_region(types, p.ty, r_idx, 0).then_some(i))
        .collect()
}

fn build_region_names(decl: &FnDecl<'_>, types: &Types) -> Vec<String> {
    decl.region_params
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            if !raw.starts_with("__") {
                return raw.clone();
            }
            if raw == "__implicit_scope" {
                return "self".to_owned();
            }
            // Synthetic `__result_scope` from bare `T@` in function signature.
            let referencing = params_referencing_region(decl, types, i as u32);
            if let [only_idx] = referencing.as_slice() {
                let pname = &decl.params[*only_idx].name;
                if !pname.is_empty()
                    && pname != "_"
                    && !decl.region_params.iter().any(|r| r == pname)
                {
                    return pname.clone();
                }
            }
            if !referencing.is_empty() {
                "anon".to_owned()
            } else {
                "return".to_owned()
            }
        })
        .collect()
}

/// Detects whether a type mismatch between `got` and `exp` is caused by
/// conflicting scope/region parameters or addressing modes, and returns
/// region-aware rendered strings plus structured conflict facts.
#[cold]
#[inline(never)]
pub(super) fn analyze_region_mismatch(
    cx: &FnCx<'_, '_, '_>,
    got: Ty,
    exp: Ty,
    got_plain: &str,
    exp_plain: &str,
) -> Option<RegionMismatchInfo> {
    let mut conflicts = Vec::new();
    let same_shape = collect_region_conflicts(cx.types, got, exp, &mut conflicts, 0);
    if conflicts.is_empty() || (got_plain != exp_plain && !same_shape) {
        return None;
    }
    let region_names = build_region_names(cx.decl, cx.types);
    let rcx = RegionFmtCtx {
        region_names: &region_names,
    };
    let got_str = format_ty_with_regions(cx.items, cx.types, got, &cx.decl.generics, &rcx);
    let exp_str = format_ty_with_regions(cx.items, cx.types, exp, &cx.decl.generics, &rcx);
    Some(RegionMismatchInfo {
        got_str,
        exp_str,
        region_names,
        conflicts,
    })
}

fn scope_fact_label(fact: ScopeArgFact, region_names: &[String]) -> String {
    match fact {
        ScopeArgFact::Param(r) => {
            let name = region_names
                .get(r as usize)
                .map(String::as_str)
                .unwrap_or("_");
            format!("@{name}")
        }
        ScopeArgFact::UnboundNative => "@_".to_owned(),
        ScopeArgFact::Compact { region, addr } => {
            let w = match addr {
                ScopeAddr::U32 => ":u32",
                ScopeAddr::U16 => ":u16",
                ScopeAddr::Native => "",
            };
            match region {
                Some(r) => {
                    let name = region_names
                        .get(r as usize)
                        .map(String::as_str)
                        .unwrap_or("_");
                    format!("@{name}{w}")
                }
                None => format!("@{w}"),
            }
        }
        ScopeArgFact::Unconstrained => "@_".to_owned(),
    }
}

fn has_related_span(d: &Diagnostic, span: Span) -> bool {
    d.related.iter().any(|r| r.span == Some(span))
}

fn ty_contains_unbound_adt(types: &Types, ty: Ty, target: AdtRef, depth: usize) -> bool {
    if depth > 24 {
        return false;
    }
    let t = types.shallow(ty);
    let d = depth + 1;
    match types.data(t) {
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            if *adt == target {
                let n = regions.len().max(scope_addrs.len());
                for i in 0..n {
                    let reg = regions.get(i).copied().flatten();
                    let addr = scope_addrs
                        .get(i)
                        .copied()
                        .map(|s| types.shallow_scope_addr(s))
                        .unwrap_or(ScopeAddrSpec::NATIVE);
                    if reg.is_none() && addr == ScopeAddrSpec::NATIVE {
                        return true;
                    }
                }
            }
            args.iter()
                .any(|a| ty_contains_unbound_adt(types, *a, target, d))
        }
        TyData::Tuple(xs) | TyData::Union { members: xs, .. } => xs
            .iter()
            .any(|x| ty_contains_unbound_adt(types, *x, target, d)),
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element)
        | TyData::Ref {
            pointee: element, ..
        }
        | TyData::ScopePtr {
            pointee: element, ..
        }
        | TyData::RawPtr {
            pointee: element, ..
        } => ty_contains_unbound_adt(types, *element, target, d),
        TyData::ErrorUnion { ok, err } => {
            ty_contains_unbound_adt(types, *ok, target, d)
                || ty_contains_unbound_adt(types, *err, target, d)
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

fn count_wildcard_scope_args(ty: &ast::TypeRef) -> usize {
    match &ty.kind {
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => args
            .iter()
            .map(|a| match a {
                ast::GenericArg::Scope(sr) => usize::from(sr.as_single_name() == Some("_")),
                ast::GenericArg::Type(sub) => count_wildcard_scope_args(sub),
                ast::GenericArg::Const(_) | ast::GenericArg::AssociatedBinding(_) => 0,
            })
            .sum(),
        ast::TypeKind::ScopePtr { ty: sub, .. }
        | ast::TypeKind::Ref { ty: sub, .. }
        | ast::TypeKind::RawPtr { ty: sub, .. }
        | ast::TypeKind::Group(sub)
        | ast::TypeKind::Optional { ty: sub }
        | ast::TypeKind::Relaxed(sub)
        | ast::TypeKind::ForScope { ty: sub, .. }
        | ast::TypeKind::Array { element: sub, .. } => count_wildcard_scope_args(sub),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter().map(count_wildcard_scope_args).sum()
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            count_wildcard_scope_args(ok) + count_wildcard_scope_args(err)
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            params.iter().map(count_wildcard_scope_args).sum::<usize>()
                + count_wildcard_scope_args(result)
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => 0,
    }
}

fn find_wildcard_scope_owner_span(ty: &ast::TypeRef) -> Option<Span> {
    match &ty.kind {
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            if args.iter().any(|a| {
                matches!(
                    a,
                    ast::GenericArg::Scope(sr) if sr.as_single_name() == Some("_")
                )
            }) {
                return Some(ty.span);
            }
            for a in args {
                if let ast::GenericArg::Type(sub) = a
                    && let Some(sp) = find_wildcard_scope_owner_span(sub)
                {
                    return Some(sp);
                }
            }
            None
        }
        ast::TypeKind::ScopePtr { ty: sub, .. }
        | ast::TypeKind::Ref { ty: sub, .. }
        | ast::TypeKind::RawPtr { ty: sub, .. }
        | ast::TypeKind::Group(sub)
        | ast::TypeKind::Optional { ty: sub }
        | ast::TypeKind::Relaxed(sub)
        | ast::TypeKind::ForScope { ty: sub, .. }
        | ast::TypeKind::Array { element: sub, .. } => find_wildcard_scope_owner_span(sub),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter().find_map(find_wildcard_scope_owner_span)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            find_wildcard_scope_owner_span(ok).or_else(|| find_wildcard_scope_owner_span(err))
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

fn replace_wildcard_scope_arg(ty: &mut ast::TypeRef, new_name: &str) -> bool {
    match &mut ty.kind {
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for a in args {
                match a {
                    ast::GenericArg::Scope(sr) if sr.as_single_name() == Some("_") => {
                        *sr = ast::ScopeRef::single(new_name);
                        return true;
                    }
                    ast::GenericArg::Type(sub) => {
                        if replace_wildcard_scope_arg(sub, new_name) {
                            return true;
                        }
                    }
                    ast::GenericArg::Scope(_)
                    | ast::GenericArg::Const(_)
                    | ast::GenericArg::AssociatedBinding(_) => {}
                }
            }
            false
        }
        ast::TypeKind::ScopePtr { ty: sub, .. }
        | ast::TypeKind::Ref { ty: sub, .. }
        | ast::TypeKind::RawPtr { ty: sub, .. }
        | ast::TypeKind::Group(sub)
        | ast::TypeKind::Optional { ty: sub }
        | ast::TypeKind::Relaxed(sub)
        | ast::TypeKind::ForScope { ty: sub, .. }
        | ast::TypeKind::Array { element: sub, .. } => replace_wildcard_scope_arg(sub, new_name),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter_mut()
                .any(|sub| replace_wildcard_scope_arg(sub, new_name))
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            replace_wildcard_scope_arg(ok, new_name) || replace_wildcard_scope_arg(err, new_name)
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn count_bare_scope_ptrs(ty: &ast::TypeRef) -> usize {
    match &ty.kind {
        ast::TypeKind::ScopePtr { ty: sub, scope } => {
            usize::from(scope.is_none()) + count_bare_scope_ptrs(sub)
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => args
            .iter()
            .map(|a| match a {
                ast::GenericArg::Type(sub) => count_bare_scope_ptrs(sub),
                ast::GenericArg::Scope(_)
                | ast::GenericArg::Const(_)
                | ast::GenericArg::AssociatedBinding(_) => 0,
            })
            .sum(),
        ast::TypeKind::Ref { ty: sub, .. }
        | ast::TypeKind::RawPtr { ty: sub, .. }
        | ast::TypeKind::Group(sub)
        | ast::TypeKind::Optional { ty: sub }
        | ast::TypeKind::Relaxed(sub)
        | ast::TypeKind::ForScope { ty: sub, .. }
        | ast::TypeKind::Array { element: sub, .. } => count_bare_scope_ptrs(sub),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter().map(count_bare_scope_ptrs).sum()
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            count_bare_scope_ptrs(ok) + count_bare_scope_ptrs(err)
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => 0,
    }
}

fn replace_bare_scope_ptr(ty: &mut ast::TypeRef, new_name: &str) -> bool {
    match &mut ty.kind {
        ast::TypeKind::ScopePtr { ty: sub, scope } => {
            if scope.is_none() {
                *scope = Some(ast::ScopeRef::single(new_name));
                return true;
            }
            replace_bare_scope_ptr(sub, new_name)
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for a in args {
                if let ast::GenericArg::Type(sub) = a
                    && replace_bare_scope_ptr(sub, new_name)
                {
                    return true;
                }
            }
            false
        }
        ast::TypeKind::Ref { ty: sub, .. }
        | ast::TypeKind::RawPtr { ty: sub, .. }
        | ast::TypeKind::Group(sub)
        | ast::TypeKind::Optional { ty: sub }
        | ast::TypeKind::Relaxed(sub)
        | ast::TypeKind::ForScope { ty: sub, .. }
        | ast::TypeKind::Array { element: sub, .. } => replace_bare_scope_ptr(sub, new_name),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter_mut()
                .any(|sub| replace_bare_scope_ptr(sub, new_name))
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            replace_bare_scope_ptr(ok, new_name) || replace_bare_scope_ptr(err, new_name)
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn format_generic_param_ast(g: &ast::GenericParam) -> String {
    match &g.kind {
        ast::GenericParamKind::Scope => format!("@{}", g.name),
        ast::GenericParamKind::Const(ty) => {
            format!("#{}: {}", g.name, zil_syntax::print::print_type(ty))
        }
        ast::GenericParamKind::Type(bounds) => {
            if bounds.is_empty() {
                g.name.clone()
            } else {
                let bs: Vec<String> = bounds.iter().map(zil_syntax::print::print_type).collect();
                format!("{}: {}", g.name, bs.join(" + "))
            }
        }
    }
}

fn pick_fresh_scope_param_name(decl: &FnDecl<'_>) -> String {
    let used: HashSet<&str> = decl
        .region_params
        .iter()
        .map(String::as_str)
        .chain(decl.ast.generics.iter().map(|g| g.name.as_str()))
        .collect();
    for candidate in ["r", "s", "r0", "r1", "r2"] {
        if !used.contains(candidate) {
            return candidate.to_owned();
        }
    }
    let mut idx = 3usize;
    loop {
        let candidate = format!("r{idx}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        idx += 1;
    }
}

fn is_return_compatible_origin(origin: Option<&ExpectedOrigin>) -> bool {
    matches!(
        origin,
        Some(
            ExpectedOrigin::FunctionReturn { .. }
                | ExpectedOrigin::Unknown
                | ExpectedOrigin::VariantArg { adt: AdtRef(0), .. }
                | ExpectedOrigin::ArrayElement { first_span: None }
        )
    )
}

fn maybe_build_signature_suggestion(
    cx: &FnCx<'_, '_, '_>,
    info: &RegionMismatchInfo,
    origin: Option<&ExpectedOrigin>,
) -> Option<zil_base::DiagnosticSuggestion> {
    if !is_return_compatible_origin(origin) {
        return None;
    }
    if info.conflicts.len() != 1 {
        return None;
    }
    let conflict = info.conflicts[0];
    let (ScopeArgFact::Param(r_idx), ScopeArgFact::UnboundNative) =
        (conflict.found, conflict.expected)
    else {
        return None;
    };
    let target_adt = conflict.adt?;
    if !ty_contains_unbound_adt(cx.types, cx.decl.result, target_adt, 0) {
        return None;
    }
    let f = cx.decl.ast;
    let ret_ast = f.return_type.as_ref()?;
    if count_wildcard_scope_args(ret_ast) != 1 {
        return None;
    }

    let raw_region_name = cx.decl.region_params.get(r_idx as usize)?;
    if !raw_region_name.starts_with("__") {
        // Explicit scope parameter already exists on the function; suggest replacing `@_`.
        let mut rewritten_ret = ret_ast.clone();
        if !replace_wildcard_scope_arg(&mut rewritten_ret, raw_region_name) {
            return None;
        }
        let ret_str = zil_syntax::print::print_type(&rewritten_ret);
        return Some(zil_base::DiagnosticSuggestion {
            id: "replace-wildcard-scope-with-param".into(),
            message: format!(
                "replace `@_` with explicit scope parameter `@{raw_region_name}` in the return type: `-> {ret_str}`"
            ),
            applicability: zil_base::SuggestionApplicability::ExplainOnly,
            edits: Vec::new(),
        });
    }

    if raw_region_name != "__result_scope" {
        return None;
    }
    // Only suggest full signature rewrite for standalone functions without complex
    // clauses where a single anonymous-scope parameter unambiguously matches `@_`.
    if cx.decl.self_ty.is_some()
        || !f.where_clause.is_empty()
        || f.with_contract.is_some()
        || f.params.iter().any(|p| p.ghost || !p.attributes.is_empty())
    {
        return None;
    }
    let ref_params = params_referencing_region(cx.decl, cx.types, r_idx);
    let [only_param_idx] = ref_params.as_slice() else {
        return None;
    };
    let target_param = f.params.get(*only_param_idx)?;
    if count_bare_scope_ptrs(&target_param.ty) != 1 {
        return None;
    }

    let fresh = pick_fresh_scope_param_name(cx.decl);
    let mut rewritten_ret = ret_ast.clone();
    if !replace_wildcard_scope_arg(&mut rewritten_ret, &fresh) {
        return None;
    }
    let mut rewritten_params = Vec::with_capacity(f.params.len());
    for (idx, p) in f.params.iter().enumerate() {
        let mut p_ty = p.ty.clone();
        if idx == *only_param_idx && !replace_bare_scope_ptr(&mut p_ty, &fresh) {
            return None;
        }
        let prefix = if p.mutable { "var " } else { "" };
        rewritten_params.push(format!(
            "{prefix}{}: {}",
            p.name,
            zil_syntax::print::print_type(&p_ty)
        ));
    }
    let mut gen_parts = Vec::with_capacity(f.generics.len() + 1);
    gen_parts.push(format!("@{fresh}"));
    for g in &f.generics {
        gen_parts.push(format_generic_param_ast(g));
    }
    let sig = format!(
        "fn {}<{}>({}) -> {}",
        f.name,
        gen_parts.join(", "),
        rewritten_params.join(", "),
        zil_syntax::print::print_type(&rewritten_ret),
    );
    Some(zil_base::DiagnosticSuggestion {
        id: "bind-explicit-scope-param".into(),
        message: format!(
            "bind the input and return scopes with an explicit scope parameter: `{sig}`"
        ),
        applicability: zil_base::SuggestionApplicability::ExplainOnly,
        edits: Vec::new(),
    })
}

/// Attaches scope/region provenance labels, explanatory notes, `scope_mismatch`
/// reason, and (when unambiguous) an explicit scope parameter signature suggestion.
#[cold]
#[inline(never)]
pub(super) fn attach_region_mismatch_details(
    cx: &FnCx<'_, '_, '_>,
    d: &mut Diagnostic,
    info: &RegionMismatchInfo,
    primary_span: Span,
    origin: Option<&ExpectedOrigin>,
) {
    d.details_mut().reason = Some("scope_mismatch".to_owned());

    // 1. Attach secondary provenance labels for each conflicting region parameter.
    let mut mentioned_params: Vec<u32> = Vec::new();
    let mut push_param = |r: u32| {
        if !mentioned_params.contains(&r) {
            mentioned_params.push(r);
        }
    };
    for c in &info.conflicts {
        for fact in [c.found, c.expected] {
            match fact {
                ScopeArgFact::Param(r)
                | ScopeArgFact::Compact {
                    region: Some(r), ..
                } => push_param(r),
                ScopeArgFact::UnboundNative
                | ScopeArgFact::Compact { region: None, .. }
                | ScopeArgFact::Unconstrained => {}
            }
        }
    }

    for r_idx in mentioned_params {
        let Some(raw) = cx.decl.region_params.get(r_idx as usize) else {
            continue;
        };
        let disp = info
            .region_names
            .get(r_idx as usize)
            .map(String::as_str)
            .unwrap_or("_");
        if raw == "__result_scope" {
            let ref_params = params_referencing_region(cx.decl, cx.types, r_idx);
            for p_idx in ref_params.into_iter().take(3) {
                let p = &cx.decl.params[p_idx];
                if p.span != primary_span && !has_related_span(d, p.span) {
                    let msg = if disp == p.name {
                        format!(
                            "scope `@{disp}` originates from anonymous scope on parameter `{}` here",
                            p.name
                        )
                    } else {
                        format!(
                            "anonymous scope `@{disp}` originates from parameter `{}` here",
                            p.name
                        )
                    };
                    d.relate(zil_base::DiagnosticRole::Input, Some(p.span), None, msg);
                }
            }
        } else if !raw.starts_with("__") {
            if let Some(gp) = cx
                .decl
                .ast
                .generics
                .iter()
                .find(|g| g.kind == ast::GenericParamKind::Scope && g.name == *raw)
            {
                if gp.span != primary_span && !has_related_span(d, gp.span) {
                    d.relate(
                        zil_base::DiagnosticRole::DefinedHere,
                        Some(gp.span),
                        None,
                        format!("scope parameter `@{disp}` declared here"),
                    );
                }
            } else {
                // Scope parameter inherited from enclosing impl/type: point to the first
                // parameter carrying it if available.
                for p_idx in params_referencing_region(cx.decl, cx.types, r_idx)
                    .into_iter()
                    .take(1)
                {
                    let p = &cx.decl.params[p_idx];
                    if p.span != primary_span && !has_related_span(d, p.span) {
                        d.relate(
                            zil_base::DiagnosticRole::Input,
                            Some(p.span),
                            None,
                            format!("scope `@{disp}` carried by parameter `{}` here", p.name),
                        );
                    }
                }
            }
        }
    }

    // If the mismatch came through a wrapper (e.g. `Some(El { u: u })` or `[El { u: u }]`)
    // that did not attach an `Expected` span, point to the `@_` in the return type when
    // provably sourced from the function return type.
    if is_return_compatible_origin(origin)
        && !d
            .related
            .iter()
            .any(|r| r.role == zil_base::DiagnosticRole::Expected)
        && let Some(ret_ast) = &cx.decl.ast.return_type
        && let Some(conflict_adt) = info.conflicts.iter().find_map(|c| {
            (c.expected == ScopeArgFact::UnboundNative)
                .then_some(c.adt)
                .flatten()
        })
        && ty_contains_unbound_adt(cx.types, cx.decl.result, conflict_adt, 0)
        && let Some(wc_span) = find_wildcard_scope_owner_span(ret_ast)
        && wc_span != primary_span
        && !has_related_span(d, wc_span)
    {
        d.relate(
            zil_base::DiagnosticRole::Expected,
            Some(wc_span),
            None,
            format!("expected `{}` because of return type", info.exp_str),
        );
    }

    // 2. Attach concise, deduplicated explanatory notes.
    let mut emitted_notes: HashSet<String> = HashSet::new();
    for c in &info.conflicts {
        let note = match (c.found, c.expected) {
            (ScopeArgFact::Param(r), ScopeArgFact::UnboundNative) => {
                let disp = info
                    .region_names
                    .get(r as usize)
                    .map(String::as_str)
                    .unwrap_or("_");
                let raw = cx
                    .decl
                    .region_params
                    .get(r as usize)
                    .map(String::as_str)
                    .unwrap_or("");
                if raw == "__result_scope" {
                    let ref_params = params_referencing_region(cx.decl, cx.types, r);
                    if let [only] = ref_params.as_slice() {
                        format!(
                            "`@_` is an unbound wildcard scope and does not unify with scope `@{disp}` from parameter `{}`; bind them with an explicit scope parameter (e.g. `<@r>`)",
                            cx.decl.params[*only].name
                        )
                    } else {
                        format!(
                            "`@_` is an unbound wildcard scope and does not unify with anonymous parameter scope `@{disp}`; introduce an explicit scope parameter to tie the scopes together"
                        )
                    }
                } else {
                    format!(
                        "`@_` is an unbound wildcard scope and does not unify with explicit scope parameter `@{disp}`; replace `@_` with `@{disp}` if they share the same scope"
                    )
                }
            }
            (ScopeArgFact::UnboundNative, ScopeArgFact::Param(r)) => {
                let disp = info
                    .region_names
                    .get(r as usize)
                    .map(String::as_str)
                    .unwrap_or("_");
                format!("unbound wildcard scope `@_` does not unify with scope parameter `@{disp}`")
            }
            (ScopeArgFact::Param(a), ScopeArgFact::Param(b)) => {
                let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                let na = info
                    .region_names
                    .get(lo as usize)
                    .map(String::as_str)
                    .unwrap_or("_");
                let nb = info
                    .region_names
                    .get(hi as usize)
                    .map(String::as_str)
                    .unwrap_or("_");
                format!(
                    "distinct scope parameters `@{na}` and `@{nb}` cannot be unified; values tied to different scopes are incompatible"
                )
            }
            (f @ ScopeArgFact::Compact { .. }, e) | (f, e @ ScopeArgFact::Compact { .. }) => {
                let fl = scope_fact_label(f, &info.region_names);
                let el = scope_fact_label(e, &info.region_names);
                format!(
                    "scope addressing modes differ (expected `{el}`, found `{fl}`); compact scope pointers do not implicitly convert across addressing modes"
                )
            }
            _ => continue,
        };
        if emitted_notes.insert(note.clone()) {
            d.notes.push(note);
        }
    }

    // 3. Attach a confirmed explicit-scope signature suggestion when unambiguous.
    if let Some(sug) = maybe_build_signature_suggestion(cx, info, origin) {
        d.details_mut().suggestions.push(sug);
    }
}

#[cfg(test)]
mod tests {
    use zil_base::{Diagnostic, DiagnosticRole, FileId, ModuleId, SourceUnit};

    fn check_diags(src: &str) -> Result<(), Vec<Diagnostic>> {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "region_diag_test.zil", src);
        let ast = zil_syntax::parse(&unit)
            .into_result()
            .expect("test source must parse");
        match crate::lower_program(
            &[crate::ModuleInput {
                path: "main".to_string(),
                ast: &ast,
                resolved_imports: None,
            }],
            crate::Limits::default(),
            None,
        ) {
            Ok(_) => Ok(()),
            Err(diags) => Err(diags),
        }
    }

    fn expect_type_mismatch(src: &str) -> Diagnostic {
        let diags = check_diags(src).expect_err("expected typeck rejection");
        diags
            .into_iter()
            .find(|d| d.code == crate::diag::TYPE_MISMATCH)
            .expect("expected E-TYPE-MISMATCH")
    }

    #[test]
    fn wildcard_return_scope_mismatch_shows_conflicting_scopes_provenance_and_suggestion() {
        let bad = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid(u: Ui@) -> El<@_> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
        let d = expect_type_mismatch(bad);
        assert!(
            d.message.contains("expected `El<@_>`, found `El<@u>`"),
            "unexpected message: {}",
            d.message
        );
        let det = d.details.as_deref().expect("details");
        assert_eq!(det.reason.as_deref(), Some("scope_mismatch"));
        assert_eq!(det.expected_type.as_deref(), Some("El<@_>"));
        assert_eq!(det.found_type.as_deref(), Some("El<@u>"));
        assert_eq!(det.constraint_source.as_deref(), Some("function_return"));
        assert!(
            d.related
                .iter()
                .any(|r| r.role == DiagnosticRole::Expected && r.message.contains("El<@_>")),
            "missing return-type expected provenance: {:?}",
            d.related
        );
        assert!(
            d.related.iter().any(|r| {
                r.role == DiagnosticRole::Input && r.message.contains("parameter `u`")
            }),
            "missing parameter scope provenance: {:?}",
            d.related
        );
        assert!(
            d.notes.iter().any(|n| n.contains("@_") && n.contains("@u")),
            "missing wildcard scope note: {:?}",
            d.notes
        );
        let sug = det
            .suggestions
            .iter()
            .find(|s| s.id == "bind-explicit-scope-param")
            .expect("expected explicit scope signature suggestion");
        assert!(
            sug.message.contains("fn kid<@r>(u: Ui@r) -> El<@r>"),
            "unexpected suggestion: {}",
            sug.message
        );

        // Applying the suggested signature must type-check cleanly.
        let fixed = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid<@r>(u: Ui@r) -> El<@r> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
        assert!(
            check_diags(fixed).is_ok(),
            "suggested signature must compile cleanly"
        );
    }

    #[test]
    fn multi_region_nested_and_named_scope_mismatches_display_distinct_scopes() {
        let cases: &[(&str, &str, &str, bool)] = &[
            (
                "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f<@a, @b>(x: El<@a>) -> El<@b> { x }\nfn main() -> i32 { 0 }\n",
                "El<@b>",
                "El<@a>",
                false,
            ),
            (
                "struct Ui { k: i32 }\nstruct Pair<@a, @b> { x: Ui@a, y: Ui@b }\nfn f<@a, @b>(p: Pair<@a, @b>) -> Pair<@b, @a> { p }\nfn main() -> i32 { 0 }\n",
                "Pair<@b, @a>",
                "Pair<@a, @b>",
                false,
            ),
            (
                "struct Ui { k: i32 }\nstruct Pair<@a, @b> { x: Ui@a, y: Ui@b }\nfn f<@a, @b>(u: Ui@a, v: Ui@b) -> Pair<@a, @_> { Pair { x: u, y: v } }\nfn main() -> i32 { 0 }\n",
                "Pair<@a, @_>",
                "Pair<@a, @b>",
                true,
            ),
            (
                "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f<@a, @b>(x: El<@a>?) -> El<@b>? { x }\nfn main() -> i32 { 0 }\n",
                "Option<El<@b>>",
                "Option<El<@a>>",
                false,
            ),
            (
                "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f<@a, @b>(xs: [El<@a>; 2]) -> [El<@b>; 2] { xs }\nfn main() -> i32 { 0 }\n",
                "[El<@b>; 2]",
                "[El<@a>; 2]",
                false,
            ),
            (
                "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f(u: Ui@) -> El<@_>? { Some(El { u: u }) }\nfn main() -> i32 { 0 }\n",
                "El<@_>",
                "El<@u>",
                true,
            ),
            (
                "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f(u: Ui@) -> [El<@_>; 1] { [El { u: u }] }\nfn main() -> i32 { 0 }\n",
                "El<@_>",
                "El<@u>",
                true,
            ),
            (
                "struct Ui { k: i32 }\nstruct Wrap<@r, T> { u: Ui@r, val: T }\nfn f(u: Ui@) -> Wrap<@_, i32> { Wrap { u: u, val: 1 } }\nfn main() -> i32 { 0 }\n",
                "Wrap<@_, i32>",
                "Wrap<@u, i32>",
                true,
            ),
            (
                "struct Ui { k: i32 }\nfn f<@a, @b>(u: Ui@a) -> Ui@b { u }\nfn main() -> i32 { 0 }\n",
                "Ui@b",
                "Ui@a",
                false,
            ),
            (
                "struct Ui { k: i32 }\ntrait Draw<@r> { fn draw(self^) -> i32; }\nfn f<@a, @b>(d: dyn Draw<@a>^) -> dyn Draw<@b>^ { d }\nfn main() -> i32 { 0 }\n",
                "dyn Draw<@b>^",
                "dyn Draw<@a>^",
                false,
            ),
            (
                "fn f<@a, @b>(t: Task<@a, i32>) -> Task<@b, i32> { t }\nfn main() -> i32 { 0 }\n",
                "Task<@b, i32>",
                "Task<@a, i32>",
                false,
            ),
            (
                "fn f<@a, @b>(k: Key<@a>) -> Key<@b> { k }\nfn main() -> i32 { 0 }\n",
                "Key<@b>",
                "Key<@a>",
                false,
            ),
        ];

        for (src, want_exp, want_found, expect_suggestion) in cases {
            let d = expect_type_mismatch(src);
            let det = d.details.as_deref().expect("details");
            assert_eq!(
                det.reason.as_deref(),
                Some("scope_mismatch"),
                "src:\n{src}\ndiag: {d:#?}"
            );
            assert_eq!(
                det.expected_type.as_deref(),
                Some(*want_exp),
                "src:\n{src}\ndiag: {d:#?}"
            );
            assert_eq!(
                det.found_type.as_deref(),
                Some(*want_found),
                "src:\n{src}\ndiag: {d:#?}"
            );
            assert_eq!(
                !det.suggestions.is_empty(),
                *expect_suggestion,
                "suggestion mismatch for src:\n{src}\ndiag: {d:#?}"
            );
        }
    }

    #[test]
    fn ambiguous_or_non_return_wildcard_cases_withhold_signature_suggestions() {
        let ambiguous_cases = [
            // Multiple anonymous-scope parameters: cannot confirm whether they share one scope.
            "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f(a: Ui@, b: Ui@) -> El<@_> { El { u: a } }\nfn main() -> i32 { 0 }\n",
            // Multiple `@_` placeholders in return type.
            "struct Ui { k: i32 }\nstruct Pair<@a, @b> { x: Ui@a, y: Ui@b }\nfn f(u: Ui@) -> Pair<@_, @_> { Pair { x: u, y: u } }\nfn main() -> i32 { 0 }\n",
            // Local annotation mismatch inside a function returning `i32`.
            "struct Ui { k: i32 }\nstruct El<@r> { u: Ui@r }\nfn f(u: Ui@) -> i32 { let e: El<@_> = El { u: u }; 0 }\nfn main() -> i32 { 0 }\n",
            // Two explicit params with two `@_` placeholders.
            "struct Ui { k: i32 }\nstruct Pair<@a, @b> { x: Ui@a, y: Ui@b }\nfn f<@a, @b>(u: Ui@a, v: Ui@b) -> Pair<@_, @_> { Pair { x: u, y: v } }\nfn main() -> i32 { 0 }\n",
        ];

        for src in ambiguous_cases {
            let d = expect_type_mismatch(src);
            let det = d.details.as_deref().expect("details");
            assert_eq!(det.reason.as_deref(), Some("scope_mismatch"));
            assert_ne!(
                det.expected_type, det.found_type,
                "rendered expected/found must remain distinct:\n{src}\n{d:#?}"
            );
            assert!(
                det.suggestions.is_empty(),
                "ambiguous case must not emit a speculative signature rewrite:\n{src}\n{d:#?}"
            );
        }
    }
}
