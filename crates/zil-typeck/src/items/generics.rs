use super::*;

/// Detects and rejects cyclic supertrait hierarchies (e.g. `trait A: B; trait B: A`).
pub(super) fn check_supertrait_cycles(traits: &[TraitDecl<'_>], diags: &mut Vec<Diagnostic>) {
    // 0 = unvisited, 1 = visiting (on active stack), 2 = visited.
    let mut state = vec![0u8; traits.len()];
    let mut reported = vec![false; traits.len()];
    pub(super) fn dfs(
        cur: usize,
        traits: &[TraitDecl<'_>],
        state: &mut [u8],
        reported: &mut [bool],
        diags: &mut Vec<Diagnostic>,
    ) {
        state[cur] = 1;
        for st in &traits[cur].supertraits {
            let next = st.trait_ref.0 as usize;
            if next >= traits.len() {
                continue;
            }
            if state[next] == 1 {
                if !reported[cur] {
                    reported[cur] = true;
                    diags.push(diag::error(
                        diag::GENERIC_BOUND,
                        traits[cur].span,
                        format!(
                            "cyclic supertrait hierarchy involving `{}` and `{}`",
                            traits[cur].name, traits[next].name
                        ),
                    ));
                }
            } else if state[next] == 0 {
                dfs(next, traits, state, reported, diags);
            }
        }
        state[cur] = 2;
    }
    for i in 0..traits.len() {
        if state[i] == 0 {
            dfs(i, traits, &mut state, &mut reported, diags);
        }
    }
}

/// Verifies that every `impl Sub for T` satisfies all supertrait bounds of `Sub`.
pub(super) fn check_trait_impl_supertraits(
    items: &Items<'_>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let impls = items.trait_impls.clone();
    for imp in &impls {
        let tr = items.trait_decl(imp.trait_ref);
        if tr.supertraits.is_empty() {
            continue;
        }
        let sub_name = tr.name.clone();
        let supertraits = tr.supertraits.clone();
        for st in &supertraits {
            let inst_bound = TraitBound {
                trait_ref: st.trait_ref,
                trait_args: st
                    .trait_args
                    .iter()
                    .map(|t| types.subst_with_self(*t, &imp.trait_args, imp.target))
                    .collect(),
                assoc_bindings: st
                    .assoc_bindings
                    .iter()
                    .map(|(n, t)| {
                        (
                            n.clone(),
                            types.subst_with_self(*t, &imp.trait_args, imp.target),
                        )
                    })
                    .collect(),
            };
            if !items.satisfies_trait_bound(imp.target, &inst_bound, &imp.generics, types) {
                let super_name = &items.trait_decl(st.trait_ref).name;
                diags.push(diag::error(
                    diag::GENERIC_BOUND,
                    imp.span,
                    format!(
                        "supertrait `{super_name}` is not implemented for the target of `impl {sub_name}`"
                    ),
                ));
            }
        }
    }
}

fn subst_impl_self_assoc(
    ty: Ty,
    target: Ty,
    trait_ref: TraitRef,
    assoc_types: &[(String, Ty)],
    types: &mut Types,
) -> Ty {
    if assoc_types.is_empty() {
        return ty;
    }
    let ty = types.shallow(ty);
    let target_sh = types.shallow(target);
    match types.data(ty).clone() {
        TyData::Assoc {
            base,
            trait_ref: opt_tr,
            name,
        } => {
            let base_s = subst_impl_self_assoc(base, target, trait_ref, assoc_types, types);
            if types.shallow(base_s) == target_sh
                && opt_tr.is_none_or(|t| t == trait_ref)
                && let Some((_, rhs)) = assoc_types.iter().find(|(n, _)| *n == name)
            {
                return *rhs;
            }
            if base_s == base {
                ty
            } else {
                types.intern(TyData::Assoc {
                    base: base_s,
                    trait_ref: opt_tr,
                    name,
                })
            }
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            let p = subst_impl_self_assoc(pointee, target, trait_ref, assoc_types, types);
            if p == pointee {
                ty
            } else {
                types.intern(TyData::Ref {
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
            let p = subst_impl_self_assoc(pointee, target, trait_ref, assoc_types, types);
            if p == pointee {
                ty
            } else {
                types.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee: p,
                })
            }
        }
        TyData::RawPtr { write, pointee } => {
            let p = subst_impl_self_assoc(pointee, target, trait_ref, assoc_types, types);
            if p == pointee {
                ty
            } else {
                types.intern(TyData::RawPtr { write, pointee: p })
            }
        }
        TyData::Tuple(elems) => {
            let next: Vec<Ty> = elems
                .iter()
                .map(|&e| subst_impl_self_assoc(e, target, trait_ref, assoc_types, types))
                .collect();
            if next == elems {
                ty
            } else {
                types.intern(TyData::Tuple(next))
            }
        }
        TyData::ErrorUnion { ok, err } => {
            let o = subst_impl_self_assoc(ok, target, trait_ref, assoc_types, types);
            let e = subst_impl_self_assoc(err, target, trait_ref, assoc_types, types);
            if o == ok && e == err {
                ty
            } else {
                types.intern(TyData::ErrorUnion { ok: o, err: e })
            }
        }
        TyData::Union { members, dedup } => {
            let next: Vec<Ty> = members
                .iter()
                .map(|&m| subst_impl_self_assoc(m, target, trait_ref, assoc_types, types))
                .collect();
            if next == members {
                ty
            } else {
                types.intern(TyData::Union {
                    members: next,
                    dedup,
                })
            }
        }
        TyData::Array { element, length } => {
            let e = subst_impl_self_assoc(element, target, trait_ref, assoc_types, types);
            if e == element {
                ty
            } else {
                types.intern(TyData::Array { element: e, length })
            }
        }
        TyData::ArrayConst { element, length } => {
            let e = subst_impl_self_assoc(element, target, trait_ref, assoc_types, types);
            if e == element {
                ty
            } else {
                types.intern(TyData::ArrayConst { element: e, length })
            }
        }
        TyData::Slice(element) => {
            let e = subst_impl_self_assoc(element, target, trait_ref, assoc_types, types);
            if e == element {
                ty
            } else {
                types.intern(TyData::Slice(e))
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
                .map(|&a| subst_impl_self_assoc(a, target, trait_ref, assoc_types, types))
                .collect();
            if next == args {
                ty
            } else {
                types.intern(TyData::Adt {
                    adt,
                    args: next,
                    regions,
                    scope_addrs,
                })
            }
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            let np: Vec<Ty> = params
                .iter()
                .map(|&p| subst_impl_self_assoc(p, target, trait_ref, assoc_types, types))
                .collect();
            let nr = subst_impl_self_assoc(result, target, trait_ref, assoc_types, types);
            if np == params && nr == result {
                ty
            } else {
                types.intern(TyData::FnPtr {
                    params: np,
                    result: nr,
                    requires_trust,
                    sync_only,
                })
            }
        }
        TyData::Opaque(kind) => {
            let next = match kind.clone() {
                OpaqueKind::Mutex(t) => OpaqueKind::Mutex(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::MutexGuard(t) => OpaqueKind::MutexGuard(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::Pool(t) => OpaqueKind::Pool(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::Cell(t) => OpaqueKind::Cell(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::Vec(t) => OpaqueKind::Vec(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::VecIntoIter(t) => OpaqueKind::VecIntoIter(subst_impl_self_assoc(
                    t,
                    target,
                    trait_ref,
                    assoc_types,
                    types,
                )),
                OpaqueKind::AsyncTask { region, result } => OpaqueKind::AsyncTask {
                    region,
                    result: subst_impl_self_assoc(result, target, trait_ref, assoc_types, types),
                },
                OpaqueKind::ForeignCallback { params, result } => OpaqueKind::ForeignCallback {
                    params: params
                        .iter()
                        .map(|&p| subst_impl_self_assoc(p, target, trait_ref, assoc_types, types))
                        .collect(),
                    result: subst_impl_self_assoc(result, target, trait_ref, assoc_types, types),
                },
                OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                } => OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args: type_args
                        .iter()
                        .map(|&a| subst_impl_self_assoc(a, target, trait_ref, assoc_types, types))
                        .collect(),
                    params: params
                        .iter()
                        .map(|&p| subst_impl_self_assoc(p, target, trait_ref, assoc_types, types))
                        .collect(),
                    result: subst_impl_self_assoc(result, target, trait_ref, assoc_types, types),
                },
                other @ (OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup) => other,
            };
            if next == kind {
                ty
            } else {
                types.intern(TyData::Opaque(next))
            }
        }
        TyData::Dyn {
            trait_ref: dtr,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => {
            let na: Vec<Ty> = trait_args
                .iter()
                .map(|&a| subst_impl_self_assoc(a, target, trait_ref, assoc_types, types))
                .collect();
            let nb: Vec<(String, Ty)> = assoc_bindings
                .iter()
                .map(|(n, t)| {
                    (
                        n.clone(),
                        subst_impl_self_assoc(*t, target, trait_ref, assoc_types, types),
                    )
                })
                .collect();
            if na == trait_args && nb == assoc_bindings {
                ty
            } else {
                types.intern(TyData::Dyn {
                    trait_ref: dtr,
                    trait_args: na,
                    trait_regions,
                    assoc_bindings: nb,
                })
            }
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            let np: Vec<Ty> = params
                .iter()
                .map(|&p| subst_impl_self_assoc(p, target, trait_ref, assoc_types, types))
                .collect();
            let nr = subst_impl_self_assoc(result, target, trait_ref, assoc_types, types);
            if np == params && nr == result {
                ty
            } else {
                types.intern(TyData::DynCallable {
                    kind,
                    params: np,
                    result: nr,
                })
            }
        }
        TyData::BoxDyn {
            trait_ref: dtr,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => {
            let na: Vec<Ty> = trait_args
                .iter()
                .map(|&a| subst_impl_self_assoc(a, target, trait_ref, assoc_types, types))
                .collect();
            let nb: Vec<(String, Ty)> = assoc_bindings
                .iter()
                .map(|(n, t)| {
                    (
                        n.clone(),
                        subst_impl_self_assoc(*t, target, trait_ref, assoc_types, types),
                    )
                })
                .collect();
            let nc =
                context.map(|c| subst_impl_self_assoc(c, target, trait_ref, assoc_types, types));
            if na == trait_args && nb == assoc_bindings && nc == context {
                ty
            } else {
                types.intern(TyData::BoxDyn {
                    trait_ref: dtr,
                    trait_args: na,
                    trait_regions,
                    assoc_bindings: nb,
                    context: nc,
                })
            }
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => ty,
    }
}

fn scope_addr_specs_compat(exp: ScopeAddrSpec, act: ScopeAddrSpec) -> bool {
    match (exp, act) {
        (ScopeAddrSpec::Concrete(a), ScopeAddrSpec::Concrete(b)) => a == b,
        (
            ScopeAddrSpec::Concrete(_) | ScopeAddrSpec::Param(_) | ScopeAddrSpec::Var(_),
            ScopeAddrSpec::Concrete(_) | ScopeAddrSpec::Param(_) | ScopeAddrSpec::Var(_),
        ) => true,
    }
}

fn trait_impl_tys_match(exp: Ty, act: Ty, types: &Types) -> bool {
    let e = types.shallow(exp);
    let a = types.shallow(act);
    if e == a {
        return true;
    }
    let ed = types.data(e);
    let ad = types.data(a);
    if matches!(ed, TyData::Error) || matches!(ad, TyData::Error) {
        return true;
    }
    if matches!(
        ed,
        TyData::OpaqueReturn { .. } | TyData::ImplCallable { .. }
    ) {
        return true;
    }
    match (ed, ad) {
        (TyData::Unit, TyData::Unit)
        | (TyData::Bool, TyData::Bool)
        | (TyData::Never, TyData::Never)
        | (TyData::SelfParam, TyData::SelfParam)
        | (TyData::Type, TyData::Type) => true,
        (TyData::Int(x), TyData::Int(y)) => x == y,
        (TyData::Float(x), TyData::Float(y)) => x == y,
        (TyData::Param(x), TyData::Param(y)) => x == y,
        (TyData::ConstParam(x), TyData::ConstParam(y)) => x == y,
        (TyData::ConstU32(x), TyData::ConstU32(y)) => x == y,
        (
            TyData::Ref {
                region: er,
                mutable: em,
                pointee: ep,
            },
            TyData::Ref {
                region: ar,
                mutable: am,
                pointee: ap,
            },
        ) => er == ar && em == am && trait_impl_tys_match(*ep, *ap, types),
        (
            TyData::ScopePtr {
                scope: er,
                addr: ea,
                pointee: ep,
            },
            TyData::ScopePtr {
                scope: ar,
                addr: aa,
                pointee: ap,
            },
        ) => er == ar && scope_addr_specs_compat(*ea, *aa) && trait_impl_tys_match(*ep, *ap, types),
        (
            TyData::RawPtr {
                write: ew,
                pointee: ep,
            },
            TyData::RawPtr {
                write: aw,
                pointee: ap,
            },
        ) => ew == aw && trait_impl_tys_match(*ep, *ap, types),
        (TyData::Tuple(es), TyData::Tuple(as_)) => {
            es.len() == as_.len()
                && es
                    .iter()
                    .zip(as_.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
        }
        (TyData::ErrorUnion { ok: eo, err: ee }, TyData::ErrorUnion { ok: ao, err: ae }) => {
            trait_impl_tys_match(*eo, *ao, types) && trait_impl_tys_match(*ee, *ae, types)
        }
        (TyData::Union { members: es, .. }, TyData::Union { members: as_, .. }) => {
            es.len() == as_.len()
                && es
                    .iter()
                    .all(|&x| as_.iter().any(|&y| trait_impl_tys_match(x, y, types)))
                && as_
                    .iter()
                    .all(|&y| es.iter().any(|&x| trait_impl_tys_match(x, y, types)))
        }
        (
            TyData::Array {
                element: ee,
                length: el,
            },
            TyData::Array {
                element: ae,
                length: al,
            },
        ) => el == al && trait_impl_tys_match(*ee, *ae, types),
        (
            TyData::ArrayConst {
                element: ee,
                length: el,
            },
            TyData::ArrayConst {
                element: ae,
                length: al,
            },
        ) => trait_impl_tys_match(*el, *al, types) && trait_impl_tys_match(*ee, *ae, types),
        (TyData::Slice(ee), TyData::Slice(ae)) => trait_impl_tys_match(*ee, *ae, types),
        (
            TyData::Adt {
                adt: ea,
                args: eargs,
                regions: er,
                ..
            },
            TyData::Adt {
                adt: aa,
                args: aargs,
                regions: ar,
                ..
            },
        ) => {
            ea == aa
                && er == ar
                && eargs.len() == aargs.len()
                && eargs
                    .iter()
                    .zip(aargs.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
        }
        (
            TyData::FnPtr {
                params: ep,
                result: er,
                requires_trust: et,
                sync_only: esync,
            },
            TyData::FnPtr {
                params: ap,
                result: ar,
                requires_trust: at,
                sync_only: async_,
            },
        ) => {
            ep.len() == ap.len()
                && et == at
                && esync == async_
                && ep
                    .iter()
                    .zip(ap.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                && trait_impl_tys_match(*er, *ar, types)
        }
        (TyData::Opaque(ek), TyData::Opaque(ak)) => match (ek, ak) {
            (OpaqueKind::Mutex(x), OpaqueKind::Mutex(y))
            | (OpaqueKind::MutexGuard(x), OpaqueKind::MutexGuard(y))
            | (OpaqueKind::Pool(x), OpaqueKind::Pool(y))
            | (OpaqueKind::Cell(x), OpaqueKind::Cell(y))
            | (OpaqueKind::Vec(x), OpaqueKind::Vec(y))
            | (OpaqueKind::VecIntoIter(x), OpaqueKind::VecIntoIter(y)) => {
                trait_impl_tys_match(*x, *y, types)
            }
            (
                OpaqueKind::ForeignCallback {
                    params: ep,
                    result: er,
                },
                OpaqueKind::ForeignCallback {
                    params: ap,
                    result: ar,
                },
            ) => {
                ep.len() == ap.len()
                    && ep
                        .iter()
                        .zip(ap.iter())
                        .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                    && trait_impl_tys_match(*er, *ar, types)
            }
            (OpaqueKind::SyncCell(x), OpaqueKind::SyncCell(y)) => x == y,
            (OpaqueKind::ScopeArena(x), OpaqueKind::ScopeArena(y)) => {
                scope_addr_specs_compat(*x, *y)
            }
            (
                OpaqueKind::AsyncTask {
                    result: x,
                    region: er,
                },
                OpaqueKind::AsyncTask {
                    result: y,
                    region: ar,
                },
            ) => er == ar && trait_impl_tys_match(*x, *y, types),
            (OpaqueKind::PoolKey(er), OpaqueKind::PoolKey(ar))
            | (OpaqueKind::AsyncTaskScope(er), OpaqueKind::AsyncTaskScope(ar)) => er == ar,
            (OpaqueKind::ForeignHandle, OpaqueKind::ForeignHandle)
            | (OpaqueKind::CVoid, OpaqueKind::CVoid)
            | (OpaqueKind::AsyncTaskGroup, OpaqueKind::AsyncTaskGroup) => true,
            (
                OpaqueKind::AsyncTaskReservation {
                    target_fn: ef,
                    region: es,
                    type_args: eta,
                    params: ep,
                    result: er,
                },
                OpaqueKind::AsyncTaskReservation {
                    target_fn: af,
                    region: as_,
                    type_args: ata,
                    params: ap,
                    result: ar,
                },
            ) => {
                ef == af
                    && es == as_
                    && eta.len() == ata.len()
                    && ep.len() == ap.len()
                    && eta
                        .iter()
                        .zip(ata.iter())
                        .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                    && ep
                        .iter()
                        .zip(ap.iter())
                        .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                    && trait_impl_tys_match(*er, *ar, types)
            }
            _ => false,
        },
        (
            TyData::Dyn {
                trait_ref: etr,
                trait_args: ea,
                trait_regions: er,
                assoc_bindings: eb,
            },
            TyData::Dyn {
                trait_ref: atr,
                trait_args: aa,
                trait_regions: ar,
                assoc_bindings: ab,
            },
        ) => {
            etr == atr
                && er == ar
                && ea.len() == aa.len()
                && eb.len() == ab.len()
                && ea
                    .iter()
                    .zip(aa.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                && eb.iter().all(|(en, et)| {
                    ab.iter()
                        .any(|(an, at)| an == en && trait_impl_tys_match(*et, *at, types))
                })
        }
        (
            TyData::DynCallable {
                kind: ek,
                params: ep,
                result: er,
            },
            TyData::DynCallable {
                kind: ak,
                params: ap,
                result: ar,
            },
        ) => {
            ek == ak
                && ep.len() == ap.len()
                && ep
                    .iter()
                    .zip(ap.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                && trait_impl_tys_match(*er, *ar, types)
        }
        (
            TyData::BoxDyn {
                trait_ref: etr,
                trait_args: ea,
                trait_regions: er,
                assoc_bindings: eb,
                context: ec,
            },
            TyData::BoxDyn {
                trait_ref: atr,
                trait_args: aa,
                trait_regions: ar,
                assoc_bindings: ab,
                context: ac,
            },
        ) => {
            etr == atr
                && er == ar
                && ea.len() == aa.len()
                && eb.len() == ab.len()
                && ea
                    .iter()
                    .zip(aa.iter())
                    .all(|(&x, &y)| trait_impl_tys_match(x, y, types))
                && eb.iter().all(|(en, et)| {
                    ab.iter()
                        .any(|(an, at)| an == en && trait_impl_tys_match(*et, *at, types))
                })
                && match (ec, ac) {
                    (None, None) => true,
                    (Some(x), Some(y)) => trait_impl_tys_match(*x, *y, types),
                    (None, Some(_)) | (Some(_), None) => false,
                }
        }
        (
            TyData::Assoc {
                base: eb,
                trait_ref: etr,
                name: en,
            },
            TyData::Assoc {
                base: ab,
                trait_ref: atr,
                name: an,
            },
        ) => {
            en == an
                && trait_impl_tys_match(*eb, *ab, types)
                && match (etr, atr) {
                    (Some(x), Some(y)) => x == y,
                    _ => true,
                }
        }
        _ => false,
    }
}

// Map trait regions before substituting Self and types already in the impl namespace.
pub(super) fn impl_method_regions(
    header: &[Option<u32>],
    base: usize,
    count: usize,
) -> Vec<Option<u32>> {
    header
        .iter()
        .copied()
        .chain((base..base + count).map(|i| Some(i as u32)))
        .collect()
}

/// Verifies at definition time (even when uncalled) that every method in every
/// `impl Trait for Target` matches its `TraitMethodDecl` in arity, method generic
/// count, parameter/receiver types, and return type.
pub(super) fn check_trait_impl_method_signatures(
    items: &Items<'_>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let impls = items.trait_impls.clone();
    for imp in &impls {
        let tr = items.trait_decl(imp.trait_ref);
        let tr_name = tr.name.clone();
        let imp_len = imp.generics.len();
        for (mname, fn_ref) in &imp.methods {
            let Some(tm) = tr.methods.iter().find(|m| m.name == *mname) else {
                continue;
            };
            let fdecl = &items.fns[fn_ref.0 as usize];
            if tm.default_ast.is_some_and(|d| std::ptr::eq(d, fdecl.ast)) {
                continue;
            }
            let act_regions = fdecl
                .region_params
                .len()
                .saturating_sub(imp.impl_region_count);
            if act_regions != tm.region_params.len() {
                diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    fdecl.ast.span,
                    format!("method `{mname}` in `impl {tr_name}` has {act_regions} region parameter(s), but trait `{tr_name}` declares {}", tm.region_params.len()),
                ));
                continue;
            }
            let region_map =
                impl_method_regions(&imp.trait_region_args, imp.impl_region_count, act_regions);
            let act_mgens = fdecl.generics.len().saturating_sub(imp_len);
            if act_mgens != tm.generics.len() {
                diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    fdecl.ast.span,
                    format!(
                        "method `{mname}` in `impl {tr_name}` has {act_mgens} generic parameter(s), but trait `{tr_name}` declares {}",
                        tm.generics.len()
                    ),
                ));
                continue;
            }
            if fdecl.params.len() != tm.params.len() {
                diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    fdecl.ast.span,
                    format!(
                        "method `{mname}` in `impl {tr_name}` has {} parameter(s), but trait `{tr_name}` declares {}",
                        fdecl.params.len(),
                        tm.params.len()
                    ),
                ));
                continue;
            }
            let mut subst_vec = imp.trait_args.clone();
            for j in 0..tm.generics.len() {
                subst_vec.push(types.intern(TyData::Param((imp_len + j) as u32)));
            }
            for (idx, (&tm_pty, act_param)) in tm.params.iter().zip(fdecl.params.iter()).enumerate()
            {
                let tm_pty = types.subst_regions(tm_pty, &region_map);
                let exp_subst = types.subst_with_self(tm_pty, &subst_vec, imp.target);
                let exp_assoc = subst_impl_self_assoc(
                    exp_subst,
                    imp.target,
                    imp.trait_ref,
                    &imp.assoc_types,
                    types,
                );
                let exp_norm = items.normalize_ty_in_env(exp_assoc, &fdecl.generics, types);
                let act_assoc = subst_impl_self_assoc(
                    act_param.ty,
                    imp.target,
                    imp.trait_ref,
                    &imp.assoc_types,
                    types,
                );
                let act_norm = items.normalize_ty_in_env(act_assoc, &fdecl.generics, types);
                if !trait_impl_tys_match(exp_norm, act_norm, types) {
                    diags.push(diag::error(
                        diag::TYPE_MISMATCH,
                        act_param.span,
                        format!(
                            "method `{mname}` in `impl {tr_name}` has incompatible type for parameter `{}` (index {idx}): does not match trait `{tr_name}` declaration",
                            act_param.name
                        ),
                    ));
                }
            }
            let tm_result = types.subst_regions(tm.result, &region_map);
            let exp_res_subst = types.subst_with_self(tm_result, &subst_vec, imp.target);
            let exp_res_assoc = subst_impl_self_assoc(
                exp_res_subst,
                imp.target,
                imp.trait_ref,
                &imp.assoc_types,
                types,
            );
            let exp_res_norm = items.normalize_ty_in_env(exp_res_assoc, &fdecl.generics, types);
            let act_res_assoc = subst_impl_self_assoc(
                fdecl.result,
                imp.target,
                imp.trait_ref,
                &imp.assoc_types,
                types,
            );
            let act_res_norm = items.normalize_ty_in_env(act_res_assoc, &fdecl.generics, types);
            if !trait_impl_tys_match(exp_res_norm, act_res_norm, types) {
                diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    fdecl.ast.span,
                    format!(
                        "method `{mname}` in `impl {tr_name}` has incompatible return type: does not match trait `{tr_name}` declaration"
                    ),
                ));
            }
        }
    }
}

const MAX_IMPLIED_BOUNDS_PER_PARAM: usize = 64;

fn closure_kind_rank(k: ClosureKind) -> u8 {
    match k {
        ClosureKind::FnOnce => 0,
        ClosureKind::FnMut => 1,
        ClosureKind::Fn => 2,
    }
}

fn is_wildcard_output_for(ty: Ty, param_idx: u32, types: &Types) -> bool {
    matches!(
        types.data(types.shallow(ty)),
        TyData::Assoc {
            base,
            trait_ref: None,
            name,
        } if name == "Output"
            && matches!(*types.data(types.shallow(*base)), TyData::Param(i) if i == param_idx)
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_generic_bound(
    target: &mut GenericInfo,
    target_param_idx: u32,
    src: &GenericInfo,
    subst_args: &[Ty],
    types: &mut Types,
    span: Span,
    diags: &mut Vec<Diagnostic>,
    reported_conflicts: &mut HashSet<(Span, u32)>,
) -> bool {
    let mut changed = false;
    if src.copy && !target.copy {
        target.copy = true;
        changed = true;
    }
    if src.send && !target.send {
        target.send = true;
        changed = true;
    }
    if src.share && !target.share {
        target.share = true;
        changed = true;
    }
    for tb in &src.traits {
        let sub_tb = TraitBound {
            trait_ref: tb.trait_ref,
            trait_args: tb
                .trait_args
                .iter()
                .map(|t| types.subst(*t, subst_args))
                .collect(),
            assoc_bindings: tb
                .assoc_bindings
                .iter()
                .map(|(n, t)| (n.clone(), types.subst(*t, subst_args)))
                .collect(),
        };
        if !target.traits.contains(&sub_tb) {
            if target.traits.len() >= MAX_IMPLIED_BOUNDS_PER_PARAM {
                if reported_conflicts.insert((span, target_param_idx)) {
                    diags.push(diag::error(
                        diag::GENERIC_BOUND,
                        span,
                        format!(
                            "implied trait bound expansion limit ({MAX_IMPLIED_BOUNDS_PER_PARAM}) exceeded for `{}`",
                            target.name
                        ),
                    ));
                }
                break;
            }
            target.traits.push(sub_tb);
            changed = true;
        }
    }
    if let Some((sk, sp, sr)) = &src.callable {
        let sub_params: Vec<Ty> = sp.iter().map(|t| types.subst(*t, subst_args)).collect();
        let sub_res = types.subst(*sr, subst_args);
        match &target.callable {
            None => {
                target.callable = Some((*sk, sub_params, sub_res));
                changed = true;
            }
            Some((ek, ep, er)) => {
                let merged_res = if *ep == sub_params {
                    if *er == sub_res {
                        Some(*er)
                    } else if is_wildcard_output_for(*er, target_param_idx, types) {
                        Some(sub_res)
                    } else if is_wildcard_output_for(sub_res, target_param_idx, types) {
                        Some(*er)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(res) = merged_res {
                    let merged_k = if closure_kind_rank(*sk) > closure_kind_rank(*ek) {
                        *sk
                    } else {
                        *ek
                    };
                    let next = (merged_k, ep.clone(), res);
                    if target.callable.as_ref() != Some(&next) {
                        target.callable = Some(next);
                        changed = true;
                    }
                } else if reported_conflicts.insert((span, target_param_idx)) {
                    diags.push(diag::error(
                        diag::GENERIC_BOUND,
                        span,
                        format!(
                            "conflicting implied callable bounds on `{}` (`spec/traits.md §3–§4`)",
                            target.name
                        ),
                    ));
                }
            }
        }
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn collect_implied_bounds_from_ty(
    ty: Ty,
    adts: &[AdtDecl],
    generics: &mut [GenericInfo],
    types: &mut Types,
    span: Span,
    diags: &mut Vec<Diagnostic>,
    reported_conflicts: &mut HashSet<(Span, u32)>,
    depth: u32,
) -> bool {
    if depth > 32 {
        return false;
    }
    let ty = types.shallow(ty);
    let mut changed = false;
    match types.data(ty).clone() {
        TyData::Adt { adt, args, .. } => {
            let adt_bounds = &adts[adt.0 as usize].generic_bounds;
            for (i, &arg) in args.iter().enumerate() {
                if let TyData::Param(pidx) = *types.data(types.shallow(arg))
                    && let Some(src_bound) = adt_bounds.get(i)
                    && let Some(target_bound) = generics.get_mut(pidx as usize)
                    && merge_generic_bound(
                        target_bound,
                        pidx,
                        src_bound,
                        &args,
                        types,
                        span,
                        diags,
                        reported_conflicts,
                    )
                {
                    changed = true;
                }
                if collect_implied_bounds_from_ty(
                    arg,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
        }
        TyData::Ref { pointee, .. }
        | TyData::ScopePtr { pointee, .. }
        | TyData::RawPtr { pointee, .. }
        | TyData::Array {
            element: pointee, ..
        }
        | TyData::ArrayConst {
            element: pointee, ..
        }
        | TyData::Slice(pointee) => {
            if collect_implied_bounds_from_ty(
                pointee,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
        }
        TyData::Tuple(ts) | TyData::Union { members: ts, .. } => {
            for t in ts {
                if collect_implied_bounds_from_ty(
                    t,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
        }
        TyData::ErrorUnion { ok, err } => {
            if collect_implied_bounds_from_ty(
                ok,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
            if collect_implied_bounds_from_ty(
                err,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
        }
        TyData::FnPtr { params, result, .. } | TyData::ImplCallable { params, result, .. } => {
            for p in params {
                if collect_implied_bounds_from_ty(
                    p,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
            if collect_implied_bounds_from_ty(
                result,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
        }
        TyData::DynCallable { params, result, .. } => {
            for t in params {
                if collect_implied_bounds_from_ty(
                    t,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
            if collect_implied_bounds_from_ty(
                result,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
        }
        TyData::Dyn {
            trait_args,
            assoc_bindings,
            ..
        }
        | TyData::BoxDyn {
            trait_args,
            assoc_bindings,
            ..
        } => {
            for t in trait_args {
                if collect_implied_bounds_from_ty(
                    t,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
            for (_, t) in assoc_bindings {
                if collect_implied_bounds_from_ty(
                    t,
                    adts,
                    generics,
                    types,
                    span,
                    diags,
                    reported_conflicts,
                    depth + 1,
                ) {
                    changed = true;
                }
            }
        }
        TyData::Assoc { base, .. } => {
            if collect_implied_bounds_from_ty(
                base,
                adts,
                generics,
                types,
                span,
                diags,
                reported_conflicts,
                depth + 1,
            ) {
                changed = true;
            }
        }
        TyData::Unit
        | TyData::Type
        | TyData::ConstU32(_)
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Opaque(_)
        | TyData::Closure { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Param(_)
        | TyData::ConstParam(_)
        | TyData::SelfParam
        | TyData::Var(_)
        | TyData::Error => {}
    }
    changed
}

fn expand_supertraits_in_generics(
    traits: &[TraitDecl<'_>],
    generics: &mut [GenericInfo],
    types: &mut Types,
    span: Span,
    diags: &mut Vec<Diagnostic>,
    reported_limits: &mut HashSet<(Span, u32)>,
) -> bool {
    let mut changed = false;
    for (pidx, g) in generics.iter_mut().enumerate() {
        let self_ty = types.intern(TyData::Param(pidx as u32));
        let mut cursor = 0;
        while cursor < g.traits.len() {
            let tb = g.traits[cursor].clone();
            cursor += 1;
            let Some(tr_decl) = traits.get(tb.trait_ref.0 as usize) else {
                continue;
            };
            for st in &tr_decl.supertraits {
                let inst = TraitBound {
                    trait_ref: st.trait_ref,
                    trait_args: st
                        .trait_args
                        .iter()
                        .map(|t| types.subst_with_self(*t, &tb.trait_args, self_ty))
                        .collect(),
                    assoc_bindings: st
                        .assoc_bindings
                        .iter()
                        .map(|(n, t)| {
                            (
                                n.clone(),
                                types.subst_with_self(*t, &tb.trait_args, self_ty),
                            )
                        })
                        .collect(),
                };
                if !g.traits.contains(&inst) {
                    if g.traits.len() >= MAX_IMPLIED_BOUNDS_PER_PARAM {
                        if reported_limits.insert((span, pidx as u32)) {
                            diags.push(diag::error(
                                diag::GENERIC_BOUND,
                                span,
                                format!(
                                    "supertrait bound expansion limit ({MAX_IMPLIED_BOUNDS_PER_PARAM}) exceeded for `{}`",
                                    g.name
                                ),
                            ));
                        }
                        break;
                    }
                    g.traits.push(inst);
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Substitutes trait generic arguments and `Self` across BOTH `traits` and `callable`
/// bounds of a `GenericInfo`, shared by default trait method materialization and
/// trait-impl method bound contract verification.
pub(super) fn subst_generic_info_with_self(
    info: &GenericInfo,
    subst_vec: &[Ty],
    self_ty: Ty,
    types: &mut Types,
) -> GenericInfo {
    let mut g = info.clone();
    for b in &mut g.traits {
        b.trait_args = b
            .trait_args
            .iter()
            .map(|t| types.subst_with_self(*t, subst_vec, self_ty))
            .collect();
        b.assoc_bindings = b
            .assoc_bindings
            .iter()
            .map(|(an, t)| (an.clone(), types.subst_with_self(*t, subst_vec, self_ty)))
            .collect();
    }
    if let Some((k, ps, r)) = g.callable.take() {
        let ps = ps
            .into_iter()
            .map(|t| types.subst_with_self(t, subst_vec, self_ty))
            .collect();
        let r = types.subst_with_self(r, subst_vec, self_ty);
        g.callable = Some((k, ps, r));
    }
    g
}

/// Verifies that an impl method's generic parameter `actual` does not require
/// stricter bounds than `expected` (from the `impl` header for impl-level params,
/// or from the `trait` method declaration for method-level params).
fn check_trait_impl_param_not_stricter(
    actual: &GenericInfo,
    expected: &GenericInfo,
    param_idx: u32,
    span: Span,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    if actual.copy && !expected.copy {
        diags.push(diag::error(
            diag::GENERIC_BOUND,
            span,
            format!(
                "trait impl method cannot add stricter `Copy` bound on `{}` than the impl/trait contract",
                actual.name
            ),
        ));
    }
    if actual.send && !expected.send {
        diags.push(diag::error(
            diag::GENERIC_BOUND,
            span,
            format!(
                "trait impl method cannot add stricter `Send` bound on `{}` than the impl/trait contract",
                actual.name
            ),
        ));
    }
    if actual.share && !expected.share {
        diags.push(diag::error(
            diag::GENERIC_BOUND,
            span,
            format!(
                "trait impl method cannot add stricter `Share` bound on `{}` than the impl/trait contract",
                actual.name
            ),
        ));
    }
    if !actual.maybe_linear && expected.maybe_linear {
        diags.push(diag::error(
            diag::GENERIC_BOUND,
            span,
            format!(
                "trait impl method cannot drop `?Linear` relaxation on `{}` from the impl/trait contract",
                actual.name
            ),
        ));
    }
    for tb in &actual.traits {
        if !expected.traits.contains(tb) {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                span,
                format!(
                    "trait impl method cannot add stricter trait bound on `{}` than the impl/trait contract",
                    actual.name
                ),
            ));
        }
    }
    if let Some((ak, ap, ar)) = &actual.callable {
        let stricter = match &expected.callable {
            None => true,
            Some((ek, ep, er)) => {
                if ap.len() != ep.len() || closure_kind_rank(*ak) > closure_kind_rank(*ek) {
                    true
                } else {
                    let params_match = ap
                        .iter()
                        .zip(ep.iter())
                        .all(|(a, e)| types.erase_regions(*a) == types.erase_regions(*e));
                    let res_match = types.erase_regions(*ar) == types.erase_regions(*er)
                        || is_wildcard_output_for(*ar, param_idx, types);
                    !(params_match && res_match)
                }
            }
        };
        if stricter {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                span,
                format!(
                    "trait impl method cannot add stricter callable bound on `{}` than the impl/trait contract",
                    actual.name
                ),
            ));
        }
    }
}

/// Propagates restricted cross-package Implied Bounds (`spec/traits.md §4`) from
/// nominal ADT headers appearing in function parameters, function return types, and
/// `impl` target types (plus acyclic supertrait graphs).
///
/// Strictly forbids inferring bounds from function bodies or private ADT fields.
pub(super) fn propagate_implied_bounds(
    items: &mut Items<'_>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let mut reported_conflicts: HashSet<(Span, u32)> = HashSet::new();
    let mut reported_limits: HashSet<(Span, u32)> = HashSet::new();

    // 1. Expand acyclic supertraits on ADT declaration-level generic bounds.
    for adt in &mut items.adts {
        expand_supertraits_in_generics(
            &items.traits,
            &mut adt.generic_bounds,
            types,
            adt.span,
            diags,
            &mut reported_limits,
        );
    }

    // 2. Trait impls: inherit from `imp.target` and `imp.trait_args`, then sync into impl methods.
    for imp_idx in 0..items.trait_impls.len() {
        let target = items.trait_impls[imp_idx].target;
        let trait_args = items.trait_impls[imp_idx].trait_args.clone();
        let span = items.trait_impls[imp_idx].span;
        let mut gens = items.trait_impls[imp_idx].generics.clone();
        for _ in 0..16 {
            let mut changed = collect_implied_bounds_from_ty(
                target,
                &items.adts,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_conflicts,
                0,
            );
            for ta in &trait_args {
                if collect_implied_bounds_from_ty(
                    *ta,
                    &items.adts,
                    &mut gens,
                    types,
                    span,
                    diags,
                    &mut reported_conflicts,
                    0,
                ) {
                    changed = true;
                }
            }
            if expand_supertraits_in_generics(
                &items.traits,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_limits,
            ) {
                changed = true;
            }
            if !changed {
                break;
            }
        }
        let imp_len = gens.len();
        let trait_ref = items.trait_impls[imp_idx].trait_ref;
        items.trait_impls[imp_idx].generics = gens.clone();
        let method_entries: Vec<(String, FnRef)> = items.trait_impls[imp_idx].methods.clone();
        let id_subst: Vec<Ty> = (0..imp_len)
            .map(|i| types.intern(TyData::Param(i as u32)))
            .collect();
        for (mname, fn_ref) in method_entries {
            let fspan = items.fns[fn_ref.0 as usize].ast.span;
            let f_generics_snapshot = items.fns[fn_ref.0 as usize].generics.clone();
            let n = imp_len.min(f_generics_snapshot.len());
            // Contract check (E0276): a trait impl method MUST NOT add stricter bounds on
            // impl-level type parameters than the impl header itself guarantees (otherwise
            // generic dispatch / `dyn` construction would observe weaker requirements than
            // the method body assumes).
            for i in 0..n {
                check_trait_impl_param_not_stricter(
                    &f_generics_snapshot[i],
                    &gens[i],
                    i as u32,
                    fspan,
                    types,
                    diags,
                );
            }
            // Also verify method-level type parameters on the impl method are not stricter
            // than the trait method declaration (after substituting trait args and self).
            if let Some(tm) = items
                .traits
                .get(trait_ref.0 as usize)
                .and_then(|tr| tr.methods.iter().find(|m| m.name == mname))
                .cloned()
            {
                let mut subst_vec = trait_args.clone();
                for j in 0..tm.generics.len() {
                    subst_vec.push(types.intern(TyData::Param((imp_len + j) as u32)));
                }
                let mut expected_tm_gens: Vec<GenericInfo> = tm
                    .generics
                    .iter()
                    .map(|tg| subst_generic_info_with_self(tg, &subst_vec, target, types))
                    .collect();
                expand_supertraits_in_generics(
                    &items.traits,
                    &mut expected_tm_gens,
                    types,
                    fspan,
                    diags,
                    &mut reported_limits,
                );
                for (j, exp_g) in expected_tm_gens.iter().enumerate() {
                    if let Some(actual_g) = f_generics_snapshot.get(imp_len + j) {
                        check_trait_impl_param_not_stricter(
                            actual_g,
                            exp_g,
                            (imp_len + j) as u32,
                            fspan,
                            types,
                            diags,
                        );
                    }
                }
            }
            let fdecl = &mut items.fns[fn_ref.0 as usize];
            for (i, src_g) in gens[..n].iter().enumerate() {
                merge_generic_bound(
                    &mut fdecl.generics[i],
                    i as u32,
                    src_g,
                    &id_subst,
                    types,
                    fspan,
                    diags,
                    &mut reported_conflicts,
                );
            }
        }
    }

    // 3. Inherent impls: inherit from `imp.target`, then merge into inherent methods
    //    without clobbering method-level `where` bounds on host generic parameters.
    for imp_idx in 0..items.inherent_impls.len() {
        let target = items.inherent_impls[imp_idx].target;
        let mut gens = items.inherent_impls[imp_idx].generics.clone();
        let span = items.inherent_impls[imp_idx]
            .methods
            .first()
            .map(|m| items.fns[m.fn_ref.0 as usize].ast.span)
            .unwrap_or_default();
        for _ in 0..16 {
            let mut changed = collect_implied_bounds_from_ty(
                target,
                &items.adts,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_conflicts,
                0,
            );
            if expand_supertraits_in_generics(
                &items.traits,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_limits,
            ) {
                changed = true;
            }
            if !changed {
                break;
            }
        }
        items.inherent_impls[imp_idx].generics = gens.clone();
        let methods: Vec<(FnRef, usize)> = items.inherent_impls[imp_idx]
            .methods
            .iter()
            .map(|m| (m.fn_ref, m.impl_generic_count))
            .collect();
        let id_subst: Vec<Ty> = (0..gens.len())
            .map(|i| types.intern(TyData::Param(i as u32)))
            .collect();
        for (fn_ref, imp_len) in methods {
            let fdecl = &mut items.fns[fn_ref.0 as usize];
            let fspan = fdecl.ast.span;
            let n = imp_len.min(fdecl.generics.len()).min(gens.len());
            for (i, src_g) in gens[..n].iter().enumerate() {
                merge_generic_bound(
                    &mut fdecl.generics[i],
                    i as u32,
                    src_g,
                    &id_subst,
                    types,
                    fspan,
                    diags,
                    &mut reported_conflicts,
                );
            }
        }
    }

    // 4. Functions & methods: inherit from parameter types and return type.
    for fn_idx in 0..items.fns.len() {
        if items.fns[fn_idx].generics.is_empty() {
            continue;
        }
        let param_tys: Vec<Ty> = items.fns[fn_idx].params.iter().map(|p| p.ty).collect();
        let result_ty = items.fns[fn_idx].result;
        let span = items.fns[fn_idx].ast.span;
        let mut gens = items.fns[fn_idx].generics.clone();
        for _ in 0..16 {
            let mut changed = false;
            for pt in &param_tys {
                if collect_implied_bounds_from_ty(
                    *pt,
                    &items.adts,
                    &mut gens,
                    types,
                    span,
                    diags,
                    &mut reported_conflicts,
                    0,
                ) {
                    changed = true;
                }
            }
            if collect_implied_bounds_from_ty(
                result_ty,
                &items.adts,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_conflicts,
                0,
            ) {
                changed = true;
            }
            if expand_supertraits_in_generics(
                &items.traits,
                &mut gens,
                types,
                span,
                diags,
                &mut reported_limits,
            ) {
                changed = true;
            }
            if !changed {
                break;
            }
        }
        items.fns[fn_idx].generics = gens;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_callable_bound(
    b: &ast::TypeRef,
    bound_param_idx: Option<u32>,
    mid: ModIdx,
    scope: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> Option<(ClosureKind, Vec<Ty>, Ty)> {
    let mut inner_lifetimes: Vec<String>;
    let (b, effective_lifetimes) = if let ast::TypeKind::ForScope {
        scope: s,
        ty: inner,
    } = &b.kind
    {
        inner_lifetimes = lifetimes.to_vec();
        inner_lifetimes.push(s.clone());
        (inner.as_ref(), inner_lifetimes.as_slice())
    } else {
        (b, lifetimes)
    };
    let ast::TypeKind::Callable {
        mode,
        params: ast_params,
        result: ast_result,
    } = &b.kind
    else {
        return None;
    };
    let kind = match mode {
        ast::CallableMode::Shared => ClosureKind::Fn,
        ast::CallableMode::Exclusive => ClosureKind::FnMut,
        ast::CallableMode::Once => ClosureKind::FnOnce,
    };
    let mut params = Vec::with_capacity(ast_params.len());
    for p in ast_params {
        params.push(
            resolve_type_with_lifetimes(
                p,
                mid,
                scope,
                effective_lifetimes,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                None,
                types,
            )
            .unwrap_or_else(|d| {
                diags.push(d);
                types.error()
            }),
        );
    }
    let result = if matches!(ast_result.kind, ast::TypeKind::Wildcard) {
        if let Some(pidx) = bound_param_idx {
            let base = types.intern(TyData::Param(pidx));
            types.intern(TyData::Assoc {
                base,
                trait_ref: None,
                name: "Output".to_string(),
            })
        } else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                ast_result.span,
                "wildcard callable return `-> _` is only allowed in generic parameter bounds (`spec/traits.md §3`)",
            ));
            types.error()
        }
    } else {
        resolve_type_with_lifetimes(
            ast_result,
            mid,
            scope,
            effective_lifetimes,
            modules,
            mod_by_path,
            adt_kinds,
            self_ty,
            None,
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        })
    };
    Some((kind, params, result))
}

/// Walks parameter type annotations, desugaring each `#Trait` occurrence into an
/// appended anonymous generic parameter (`__anon_k`) and rejecting nested `#Trait`
/// inside callable signatures (`Fn^`/`Fn~`/`Fn`/`fn`) in v1 (`spec/traits.md §1.4`).
#[allow(clippy::too_many_arguments)]
pub(super) fn desugar_param_anonymous_bounds(
    params: &[ast::Param],
    generics: &mut Vec<GenericInfo>,
    scope: &mut Vec<String>,
    lifetimes: &[String],
    mid: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> HashMap<Span, u32> {
    let mut anon_map = HashMap::new();
    for p in params {
        collect_anon_bounds_in_type(
            &p.ty,
            false,
            &mut anon_map,
            generics,
            scope,
            lifetimes,
            mid,
            modules,
            mod_by_path,
            adt_kinds,
            self_ty,
            types,
            diags,
        );
    }
    anon_map
}

#[allow(clippy::too_many_arguments)]
fn collect_anon_bounds_in_type(
    t: &ast::TypeRef,
    in_callable: bool,
    anon_map: &mut HashMap<Span, u32>,
    generics: &mut Vec<GenericInfo>,
    scope: &mut Vec<String>,
    lifetimes: &[String],
    mid: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    match &t.kind {
        ast::TypeKind::AnonymousBound(bounds) => {
            if in_callable {
                diags.push(diag::error(
                    "E-ANON-BOUND-NESTED-FN",
                    t.span,
                    "anonymous `#Trait` inside a callable parameter or return type is not supported; use a named generic parameter",
                ));
                return;
            }
            for b in bounds {
                check_no_nested_anon_in_bound(b, diags);
            }
            let idx = generics.len() as u32;
            let name = format!("__anon_{idx}");
            let mut info = GenericInfo {
                name: name.clone(),
                copy: false,
                maybe_linear: false,
                send: false,
                share: false,
                traits: Vec::new(),
                callable: None,
                const_ty: None,
            };
            for b in bounds {
                apply_single_bound_with_self(
                    b,
                    &mut info,
                    Some(idx),
                    mid,
                    scope,
                    lifetimes,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    self_ty,
                    types,
                    diags,
                );
            }
            generics.push(info);
            scope.push(name);
            anon_map.insert(t.span, idx);
        }
        ast::TypeKind::Callable { params, result, .. }
        | ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                collect_anon_bounds_in_type(
                    p,
                    true,
                    anon_map,
                    generics,
                    scope,
                    lifetimes,
                    mid,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    self_ty,
                    types,
                    diags,
                );
            }
            collect_anon_bounds_in_type(
                result,
                true,
                anon_map,
                generics,
                scope,
                lifetimes,
                mid,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                types,
                diags,
            );
        }
        ast::TypeKind::Ref { ty, .. }
        | ast::TypeKind::ScopePtr { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Group(ty)
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::ForScope { ty, .. }
        | ast::TypeKind::Array { element: ty, .. } => {
            collect_anon_bounds_in_type(
                ty,
                in_callable,
                anon_map,
                generics,
                scope,
                lifetimes,
                mid,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                types,
                diags,
            );
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_anon_bounds_in_type(
                ok,
                in_callable,
                anon_map,
                generics,
                scope,
                lifetimes,
                mid,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                types,
                diags,
            );
            collect_anon_bounds_in_type(
                err,
                in_callable,
                anon_map,
                generics,
                scope,
                lifetimes,
                mid,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                types,
                diags,
            );
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            for inner in ts {
                collect_anon_bounds_in_type(
                    inner,
                    in_callable,
                    anon_map,
                    generics,
                    scope,
                    lifetimes,
                    mid,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    self_ty,
                    types,
                    diags,
                );
            }
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for a in args {
                if let ast::GenericArg::Type(inner) = a {
                    collect_anon_bounds_in_type(
                        inner,
                        in_callable,
                        anon_map,
                        generics,
                        scope,
                        lifetimes,
                        mid,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        self_ty,
                        types,
                        diags,
                    );
                }
            }
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

fn check_no_nested_anon_in_bound(t: &ast::TypeRef, diags: &mut Vec<Diagnostic>) {
    match &t.kind {
        ast::TypeKind::AnonymousBound(_) => {
            diags.push(diag::error(
                "E-ANON-BOUND-NESTED-FN",
                t.span,
                "nested anonymous `#Trait` inside a trait or callable bound is not supported; use a named generic parameter",
            ));
        }
        ast::TypeKind::Callable { params, result, .. }
        | ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                check_no_nested_anon_in_bound(p, diags);
            }
            check_no_nested_anon_in_bound(result, diags);
        }
        ast::TypeKind::Ref { ty, .. }
        | ast::TypeKind::ScopePtr { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Group(ty)
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::ForScope { ty, .. }
        | ast::TypeKind::Array { element: ty, .. } => check_no_nested_anon_in_bound(ty, diags),
        ast::TypeKind::ErrorUnion { ok, err } => {
            check_no_nested_anon_in_bound(ok, diags);
            check_no_nested_anon_in_bound(err, diags);
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            for inner in ts {
                check_no_nested_anon_in_bound(inner, diags);
            }
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for a in args {
                match a {
                    ast::GenericArg::Type(inner) => check_no_nested_anon_in_bound(inner, diags),
                    ast::GenericArg::AssociatedBinding(b) => {
                        if let ast::DynBindingKind::Type { value, .. } = &b.kind {
                            check_no_nested_anon_in_bound(value, diags);
                        }
                    }
                    ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => {}
                }
            }
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_trait_bound_args(
    args: &[ast::GenericArg],
    span: Span,
    mid: ModIdx,
    scope: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<Ty>, Vec<(String, Ty)>) {
    let mut targs = Vec::new();
    let mut assoc_bindings = Vec::new();
    for a in args {
        match a {
            ast::GenericArg::Type(t) => {
                targs.push(
                    resolve_type_with_lifetimes(
                        t,
                        mid,
                        scope,
                        lifetimes,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        self_ty,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    }),
                );
            }
            ast::GenericArg::AssociatedBinding(binding) => match &binding.kind {
                ast::DynBindingKind::Type { member, value } if member.len() == 1 => {
                    let val_ty = resolve_type_with_lifetimes(
                        value,
                        mid,
                        scope,
                        lifetimes,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        self_ty,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    assoc_bindings.push((member[0].clone(), val_ty));
                }
                ast::DynBindingKind::Type { .. }
                | ast::DynBindingKind::Constant { .. }
                | ast::DynBindingKind::Method { .. } => {
                    diags.push(diag::unsupported(
                        "unsupported associated binding in trait bound",
                        binding.span,
                    ));
                }
            },
            ast::GenericArg::Scope(_) => {}
            ast::GenericArg::Const(_) => {
                diags.push(diag::unsupported("non-type trait arguments", span));
            }
        }
    }
    (targs, assoc_bindings)
}

pub(super) fn legacy_trait_replacement(name: &str) -> Option<&'static str> {
    match name {
        "Transfer" => Some("Send"),
        "Sync" => Some("Share"),
        _ => None,
    }
}

pub(super) fn is_reserved_capability_trait(name: &str) -> bool {
    matches!(
        name,
        "Send" | "Share" | "Linear" | "StableAddr" | "SyncOnly"
    )
}

pub(super) fn is_builtin_marker_bound(name: &str) -> bool {
    is_reserved_capability_trait(name) || matches!(name, "ClosedEnvironment" | "ThreadCallable")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_single_bound(
    b: &ast::TypeRef,
    info: &mut GenericInfo,
    bound_param_idx: Option<u32>,
    mid: ModIdx,
    scope: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    apply_single_bound_with_self(
        b,
        info,
        bound_param_idx,
        mid,
        scope,
        lifetimes,
        modules,
        mod_by_path,
        adt_kinds,
        None,
        types,
        diags,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_single_bound_with_self(
    b: &ast::TypeRef,
    info: &mut GenericInfo,
    bound_param_idx: Option<u32>,
    mid: ModIdx,
    scope: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    if let Some(c) = resolve_callable_bound(
        b,
        bound_param_idx,
        mid,
        scope,
        lifetimes,
        modules,
        mod_by_path,
        adt_kinds,
        self_ty,
        types,
        diags,
    ) {
        if let Some(existing) = &info.callable
            && existing != &c
        {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                b.span,
                format!(
                    "conflicting multiple callable bounds on `{}` make `Output` ambiguous (`spec/traits.md §3`)",
                    info.name
                ),
            ));
        } else {
            info.callable = Some(c);
        }
        return;
    }
    if let ast::TypeKind::Relaxed(inner) = &b.kind {
        if let ast::TypeKind::Named { path, args } = &inner.kind
            && args.is_empty()
            && path == &["Linear"]
        {
            info.maybe_linear = true;
        } else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                b.span,
                "only `?Linear` is supported as a relaxed generic bound",
            ));
        }
        return;
    }
    if let ast::TypeKind::Named { path, args } = &b.kind {
        if args.is_empty() && path == &["Copy"] {
            info.copy = true;
        } else if args.is_empty() && path == &["Send"] {
            info.send = true;
        } else if args.is_empty() && path == &["Share"] {
            info.share = true;
        } else if args.is_empty()
            && let [s] = path.as_slice()
            && let Some(repl) = legacy_trait_replacement(s)
        {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                b.span,
                format!("legacy trait `{s}` has been renamed; use `{repl}` instead"),
            ));
        } else if args.is_empty() && matches!(path.as_slice(), [s] if is_builtin_marker_bound(s)) {
        } else if let Some(ItemRef::Trait(tr)) = lookup_item_in(modules, mod_by_path, mid, path) {
            let (trait_args, assoc_bindings) = resolve_trait_bound_args(
                args,
                b.span,
                mid,
                scope,
                lifetimes,
                modules,
                mod_by_path,
                adt_kinds,
                self_ty,
                types,
                diags,
            );
            info.traits.push(TraitBound {
                trait_ref: tr,
                trait_args,
                assoc_bindings,
            });
        } else {
            diags.push(diag::unsupported("unknown trait bound", b.span));
        }
    } else {
        diags.push(diag::unsupported("non-named trait bound", b.span));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn type_generics(
    mid: ModIdx,
    generics: &[ast::GenericParam],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<GenericInfo>, Vec<String>) {
    type_generics_in_scope(
        mid,
        generics,
        &[],
        &[],
        modules,
        mod_by_path,
        adt_kinds,
        types,
        diags,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn type_generics_in_scope(
    mid: ModIdx,
    generics: &[ast::GenericParam],
    outer_scope: &[String],
    outer_lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<GenericInfo>, Vec<String>) {
    let mut scope: Vec<String> = outer_scope.to_vec();
    scope.extend(
        generics
            .iter()
            .filter(|g| matches!(g.kind, ast::GenericParamKind::Type(_)))
            .map(|g| g.name.clone()),
    );
    let mut regions = Vec::new();
    for g in generics {
        if matches!(g.kind, ast::GenericParamKind::Scope) {
            regions.push(g.name.clone());
        }
    }
    let mut full_lifetimes: Vec<String> = outer_lifetimes.to_vec();
    full_lifetimes.extend(regions.iter().cloned());

    let mut out = Vec::new();
    for g in generics {
        match &g.kind {
            ast::GenericParamKind::Type(bounds) => {
                let bound_param_idx = scope.iter().rposition(|n| n == &g.name).map(|i| i as u32);
                let mut info = GenericInfo {
                    name: g.name.clone(),
                    copy: false,
                    maybe_linear: false,
                    send: false,
                    share: false,
                    traits: Vec::new(),
                    callable: None,
                    const_ty: None,
                };
                for b in bounds {
                    apply_single_bound(
                        b,
                        &mut info,
                        bound_param_idx,
                        mid,
                        &scope,
                        &full_lifetimes,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        types,
                        diags,
                    );
                }
                out.push(info);
            }
            ast::GenericParamKind::Scope => {}
            ast::GenericParamKind::Const(ty_ref) => {
                let cty = match resolve_type_with_lifetimes(
                    ty_ref,
                    mid,
                    &[],
                    &[],
                    modules,
                    mod_by_path,
                    adt_kinds,
                    None,
                    None,
                    types,
                ) {
                    Ok(t) => t,
                    Err(d) => {
                        diags.push(d);
                        types.error()
                    }
                };
                if !matches!(types.data(cty), TyData::Int(_) | TyData::Error) {
                    diags.push(diag::unsupported(
                        "non-integer const generic parameter",
                        ty_ref.span,
                    ));
                }
                out.push(GenericInfo {
                    name: g.name.clone(),
                    copy: true,
                    maybe_linear: false,
                    send: true,
                    share: true,
                    traits: Vec::new(),
                    callable: None,
                    const_ty: Some(cty),
                });
            }
        }
    }
    (out, regions)
}

/// Applies `where`-clause predicates onto `generics` (for type-parameter subjects)
/// and returns any remaining non-parameter `(subject_ty, TraitBound)` predicates.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_where_clause(
    where_clause: &[ast::BoundClause],
    generics: &mut [GenericInfo],
    scope: &[String],
    lifetimes: &[String],
    mid: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> Vec<(Ty, TraitBound)> {
    let mut extra = Vec::new();
    for clause in where_clause {
        match &clause.subject {
            ast::BoundSubject::Scope(_) => {}
            ast::BoundSubject::Type(subj_ty) => {
                if let ast::TypeKind::Named { path, args } = &subj_ty.kind
                    && args.is_empty()
                    && let [name] = path.as_slice()
                    && let Some(idx) = scope.iter().rposition(|g| g == name)
                    && idx < generics.len()
                {
                    for b in &clause.bounds {
                        apply_single_bound(
                            b,
                            &mut generics[idx],
                            Some(idx as u32),
                            mid,
                            scope,
                            lifetimes,
                            modules,
                            mod_by_path,
                            adt_kinds,
                            types,
                            diags,
                        );
                    }
                } else {
                    let resolved_subj = resolve_type_with_lifetimes(
                        subj_ty,
                        mid,
                        scope,
                        lifetimes,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        None,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    for b in &clause.bounds {
                        if let ast::TypeKind::Named { path, args } = &b.kind {
                            if args.is_empty()
                                && let [s] = path.as_slice()
                                && let Some(repl) = legacy_trait_replacement(s)
                            {
                                diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    b.span,
                                    format!(
                                        "legacy trait `{s}` has been renamed; use `{repl}` instead"
                                    ),
                                ));
                            } else if args.is_empty()
                                && matches!(
                                    path.as_slice(),
                                    [s] if matches!(
                                        s.as_str(),
                                        "Copy"
                                    ) || is_builtin_marker_bound(s)
                                )
                            {
                            } else if let Some(ItemRef::Trait(tr)) =
                                lookup_item_in(modules, mod_by_path, mid, path)
                            {
                                let (trait_args, assoc_bindings) = resolve_trait_bound_args(
                                    args,
                                    b.span,
                                    mid,
                                    scope,
                                    lifetimes,
                                    modules,
                                    mod_by_path,
                                    adt_kinds,
                                    None,
                                    types,
                                    diags,
                                );
                                extra.push((
                                    resolved_subj,
                                    TraitBound {
                                        trait_ref: tr,
                                        trait_args,
                                        assoc_bindings,
                                    },
                                ));
                            } else {
                                diags.push(diag::unsupported(
                                    "unsupported where-clause bound",
                                    b.span,
                                ));
                            }
                        } else {
                            diags.push(diag::unsupported("unsupported where-clause bound", b.span));
                        }
                    }
                }
            }
        }
    }
    extra
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_trait<'a>(
    trait_ref: TraitRef,
    mid: ModIdx,
    tr: &'a ast::TraitDecl,
    span: Span,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adt_names: &[String],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> TraitDecl<'a> {
    let (generics, tr_lifetimes) = type_generics(
        mid,
        &tr.generics,
        modules,
        mod_by_path,
        adt_kinds,
        types,
        diags,
    );
    let scope: Vec<String> = generics.iter().map(|g| g.name.clone()).collect();
    let self_param = types.intern(TyData::SelfParam);

    // Collect declared associated type names on this trait.
    let mut assoc_types = Vec::new();
    for m in &tr.members {
        if let ast::ItemKind::TypeAlias(ta) = &m.kind {
            assoc_types.push(ta.name.clone());
        }
    }

    // Collect supertrait bounds (`trait Sub: Super1 + Super2<T>`).
    let mut supertraits = Vec::new();
    for b in &tr.bounds {
        if let ast::TypeKind::Named { path, args } = &b.kind {
            if args.is_empty()
                && let [s] = path.as_slice()
                && let Some(repl) = legacy_trait_replacement(s)
            {
                diags.push(diag::error(
                    diag::GENERIC_BOUND,
                    b.span,
                    format!("legacy trait `{s}` has been renamed; use `{repl}` instead"),
                ));
                continue;
            } else if args.is_empty()
                && matches!(
                    path.as_slice(),
                    [s] if s == "Copy"
                        || is_builtin_marker_bound(s)
                )
            {
                continue;
            } else if let Some(ItemRef::Trait(super_ref)) =
                lookup_item_in(modules, mod_by_path, mid, path)
            {
                let (trait_args, assoc_bindings) = resolve_trait_bound_args(
                    args,
                    b.span,
                    mid,
                    &scope,
                    &tr_lifetimes,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    Some(self_param),
                    types,
                    diags,
                );
                supertraits.push(TraitBound {
                    trait_ref: super_ref,
                    trait_args,
                    assoc_bindings,
                });
            } else {
                diags.push(diag::error(
                    diag::NAME_UNRESOLVED,
                    b.span,
                    format!("unknown supertrait `{}`", path.join(".")),
                ));
            }
        } else {
            diags.push(diag::unsupported("non-named supertrait bound", b.span));
        }
    }

    let mut methods = Vec::new();
    for m in &tr.members {
        match &m.kind {
            ast::ItemKind::TypeAlias(_) => continue,
            ast::ItemKind::Function(f) => {
                let (m_generics, m_lifetimes) = type_generics_in_scope(
                    mid,
                    &f.generics,
                    &scope,
                    &tr_lifetimes,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    types,
                    diags,
                );
                let mut combined_generics = generics.clone();
                combined_generics.extend(m_generics);
                let mut m_scope = scope.clone();
                m_scope.extend(
                    combined_generics[generics.len()..]
                        .iter()
                        .map(|g| g.name.clone()),
                );
                let mut full_lifetimes = tr_lifetimes.clone();
                full_lifetimes.extend(m_lifetimes.iter().cloned());
                if !f.where_clause.is_empty() {
                    let _ = apply_where_clause(
                        &f.where_clause,
                        &mut combined_generics,
                        &m_scope,
                        &full_lifetimes,
                        mid,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        types,
                        diags,
                    );
                }
                let anon_map = desugar_param_anonymous_bounds(
                    &f.params,
                    &mut combined_generics,
                    &mut m_scope,
                    &full_lifetimes,
                    mid,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    Some(self_param),
                    types,
                    diags,
                );
                let m_generics = combined_generics.split_off(generics.len());
                let mut params = Vec::new();
                for p in &f.params {
                    let ty = resolve_type_full_ext(
                        &p.ty,
                        mid,
                        &m_scope,
                        &full_lifetimes,
                        modules,
                        mod_by_path,
                        adt_kinds,
                        &[],
                        Some(self_param),
                        None,
                        None,
                        &[],
                        &anon_map,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    let ty = qualify_self_assoc(ty, self_param, trait_ref, &assoc_types, types);
                    params.push(ty);
                }
                let result = match &f.return_type {
                    Some(t) => {
                        let ty = resolve_type_with_lifetimes(
                            t,
                            mid,
                            &m_scope,
                            &full_lifetimes,
                            modules,
                            mod_by_path,
                            adt_kinds,
                            Some(self_param),
                            None,
                            types,
                        )
                        .unwrap_or_else(|d| {
                            diags.push(d);
                            types.error()
                        });
                        qualify_self_assoc(ty, self_param, trait_ref, &assoc_types, types)
                    }
                    None => types.unit(),
                };
                let sync_only = f.with_contract.as_ref().is_some_and(|c| {
                    c.items
                        .iter()
                        .any(|it| matches!(it, ast::ContractItem::Sync(_)))
                });
                let requires_trust = f.with_contract.as_ref().is_some_and(|c| {
                    c.items
                        .iter()
                        .any(|it| matches!(it, ast::ContractItem::Trust(_)))
                });
                let mut scope_contracts = Vec::new();
                if let Some(c) = &f.with_contract {
                    let resolve_adt = |prefix: &[String]| -> Option<String> {
                        match lookup_item_in(modules, mod_by_path, mid, prefix) {
                            Some(ItemRef::Adt(r)) => adt_names.get(r.0 as usize).cloned(),
                            Some(ItemRef::TypeAlias(tm, ti)) => {
                                let (_, target) = modules[tm.0 as usize].type_aliases[ti as usize];
                                if let TyData::Adt { adt, .. } = types.data(target) {
                                    adt_names.get(adt.0 as usize).cloned()
                                } else {
                                    None
                                }
                            }
                            Some(
                                ItemRef::Fn(_)
                                | ItemRef::Foreign(_)
                                | ItemRef::Trait(_)
                                | ItemRef::Const(_),
                            )
                            | None => None,
                        }
                    };
                    for it in &c.items {
                        if let ast::ContractItem::Access(access) = it
                            && let ast::AccessTarget::Scope(scope_ref) = &access.scope
                            && let Some(sname) = scope_ref.as_single_name()
                            && let Some(ridx) = full_lifetimes.iter().rposition(|r| r == sname)
                        {
                            scope_contracts.push(decls::lower_scope_access_contract(
                                ridx as u32,
                                &access.mode,
                                &resolve_adt,
                            ));
                        }
                    }
                }
                if matches!(f.body, ast::FunctionBody::Declaration) {
                    for ridx in 0..full_lifetimes.len() {
                        let r = ridx as u32;
                        if !scope_contracts.iter().any(|sc| sc.scope_region == r) {
                            scope_contracts.push(zil_ir::body::ScopeAccessContract::none(r));
                        }
                    }
                }
                scope_contracts.sort();
                scope_contracts.dedup();
                let must_use = decls::parse_must_use_attr(&m.attributes, diags);
                methods.push(TraitMethodDecl {
                    name: f.name.clone(),
                    generics: m_generics,
                    region_params: m_lifetimes,
                    params,
                    result,
                    sync_only,
                    requires_trust,
                    scope_contracts,
                    must_use,
                    default_ast: if matches!(f.body, ast::FunctionBody::Declaration) {
                        None
                    } else {
                        Some(f)
                    },
                    span: m.span,
                });
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Meta(_) => {
                diags.push(diag::unsupported("non-function trait member", m.span));
            }
        }
    }
    TraitDecl {
        module: mid,
        name: qualify(&modules[mid.0 as usize].path, &tr.name),
        generics,
        region_params: tr_lifetimes,
        supertraits,
        assoc_types,
        methods,
        span,
    }
}
