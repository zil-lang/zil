use super::*;

/// Resolves a written type in the scope of module `from`, `generics`, and `lifetimes`.
#[allow(clippy::result_large_err)] // `Diagnostic` is the workspace-wide error type.
pub fn resolve_type(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    items: &Items<'_>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    resolve_type_with_self(t, from, generics, lifetimes, None, items, types)
}

#[allow(clippy::result_large_err)] // `Diagnostic` is the workspace-wide error type.
pub fn resolve_type_with_self(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    self_ty: Option<Ty>,
    items: &Items<'_>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    resolve_type_full(
        t,
        from,
        generics,
        lifetimes,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        &items.adt_implicit_scope,
        self_ty,
        None,
        None,
        &[],
        types,
    )
}

/// Resolves a written type inside a function body with knowledge of the active
/// bare-scope default and local scope bindings (`blk`, `struct @S` locals, etc.).
#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub fn resolve_type_in_body(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    self_ty: Option<Ty>,
    bare_scope: Option<BareScopeDefault>,
    local_scopes: &[LocalScopeBinding],
    items: &Items<'_>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    resolve_type_full(
        t,
        from,
        generics,
        lifetimes,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        &items.adt_implicit_scope,
        self_ty,
        None,
        bare_scope,
        local_scopes,
        types,
    )
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(super) fn resolve_type_in(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    owner_fn: Option<FnRef>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    resolve_type_full(
        t,
        from,
        generics,
        &[],
        modules,
        mod_by_path,
        adt_kinds,
        &[],
        self_ty,
        owner_fn,
        None,
        &[],
        types,
    )
}

/// Attaches `trait_ref` to unqualified `Assoc { base: self_ty, trait_ref: None, name }`
/// projections when `name` is declared directly on `trait_ref`, so normalization
/// disambiguates associated types of the same name across multiple traits.
pub(super) fn qualify_self_assoc(
    ty: Ty,
    self_ty: Ty,
    trait_ref: TraitRef,
    local_assoc_types: &[String],
    types: &mut Types,
) -> Ty {
    if local_assoc_types.is_empty() {
        return ty;
    }
    match types.data(ty).clone() {
        TyData::Assoc {
            base,
            trait_ref: existing,
            name,
        } => {
            let base = qualify_self_assoc(base, self_ty, trait_ref, local_assoc_types, types);
            let qualified = if existing.is_none()
                && base == self_ty
                && local_assoc_types.iter().any(|a| a == &name)
            {
                Some(trait_ref)
            } else {
                existing
            };
            types.intern(TyData::Assoc {
                base,
                trait_ref: qualified,
                name,
            })
        }
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            let args = args
                .into_iter()
                .map(|a| qualify_self_assoc(a, self_ty, trait_ref, local_assoc_types, types))
                .collect();
            types.intern(TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            })
        }
        TyData::Tuple(items) => {
            let items = items
                .into_iter()
                .map(|a| qualify_self_assoc(a, self_ty, trait_ref, local_assoc_types, types))
                .collect();
            types.intern(TyData::Tuple(items))
        }
        TyData::Array { element, length } => {
            let element = qualify_self_assoc(element, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::Array { element, length })
        }
        TyData::ArrayConst { element, length } => {
            let element = qualify_self_assoc(element, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::ArrayConst { element, length })
        }
        TyData::Slice(element) => {
            let element = qualify_self_assoc(element, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::Slice(element))
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            let pointee = qualify_self_assoc(pointee, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::Ref {
                region,
                mutable,
                pointee,
            })
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            let pointee = qualify_self_assoc(pointee, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::ScopePtr {
                scope,
                addr,
                pointee,
            })
        }
        TyData::RawPtr { write, pointee } => {
            let pointee = qualify_self_assoc(pointee, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::RawPtr { write, pointee })
        }
        TyData::ErrorUnion { ok, err } => {
            let ok = qualify_self_assoc(ok, self_ty, trait_ref, local_assoc_types, types);
            let err = qualify_self_assoc(err, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::ErrorUnion { ok, err })
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            let params = params
                .into_iter()
                .map(|a| qualify_self_assoc(a, self_ty, trait_ref, local_assoc_types, types))
                .collect();
            let result = qualify_self_assoc(result, self_ty, trait_ref, local_assoc_types, types);
            types.intern(TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            })
        }
        TyData::Union {
            members: items,
            dedup,
        } => {
            let items = items
                .into_iter()
                .map(|a| qualify_self_assoc(a, self_ty, trait_ref, local_assoc_types, types))
                .collect();
            types.canonicalize_union_raw(items, dedup)
        }
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Opaque(_)
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Var(_)
        | TyData::Error => ty,
    }
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(super) fn resolve_type_with_lifetimes(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    self_ty: Option<Ty>,
    owner_fn: Option<FnRef>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    resolve_type_full(
        t,
        from,
        generics,
        lifetimes,
        modules,
        mod_by_path,
        adt_kinds,
        &[],
        self_ty,
        owner_fn,
        None,
        &[],
        types,
    )
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(super) fn resolve_type_full(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adt_implicit_scope: &[bool],
    self_ty: Option<Ty>,
    owner_fn: Option<FnRef>,
    bare_scope: Option<BareScopeDefault>,
    local_scopes: &[LocalScopeBinding],
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    let empty_anon = HashMap::new();
    resolve_type_full_ext(
        t,
        from,
        generics,
        lifetimes,
        modules,
        mod_by_path,
        adt_kinds,
        adt_implicit_scope,
        self_ty,
        owner_fn,
        bare_scope,
        local_scopes,
        &empty_anon,
        None,
        types,
    )
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(super) fn resolve_type_full_ext(
    t: &ast::TypeRef,
    from: ModIdx,
    generics: &[String],
    lifetimes: &[String],
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adt_implicit_scope: &[bool],
    self_ty: Option<Ty>,
    owner_fn: Option<FnRef>,
    bare_scope: Option<BareScopeDefault>,
    local_scopes: &[LocalScopeBinding],
    anon_map: &HashMap<Span, u32>,
    opaque_bounds_out: Option<&mut Option<GenericInfo>>,
    types: &mut Types,
) -> Result<Ty, Diagnostic> {
    macro_rules! rec {
        ($ty_ast:expr) => {
            resolve_type_full_ext(
                $ty_ast,
                from,
                generics,
                lifetimes,
                modules,
                mod_by_path,
                adt_kinds,
                adt_implicit_scope,
                self_ty,
                None,
                bare_scope,
                local_scopes,
                anon_map,
                None,
                types,
            )
        };
        ($ty_ast:expr, $bs:expr) => {
            resolve_type_full_ext(
                $ty_ast,
                from,
                generics,
                lifetimes,
                modules,
                mod_by_path,
                adt_kinds,
                adt_implicit_scope,
                self_ty,
                None,
                $bs,
                local_scopes,
                anon_map,
                None,
                types,
            )
        };
    }
    match &t.kind {
        ast::TypeKind::Named { path, args } => {
            if let [base, assoc] = path.as_slice()
                && args.is_empty()
            {
                if base == "Self"
                    && let Some(st) = self_ty
                {
                    return Ok(types.intern(TyData::Assoc {
                        base: st,
                        trait_ref: None,
                        name: assoc.clone(),
                    }));
                }
                if let Some(i) = generics.iter().rposition(|g| g == base) {
                    let base_ty = types.intern(TyData::Param(i as u32));
                    return Ok(types.intern(TyData::Assoc {
                        base: base_ty,
                        trait_ref: None,
                        name: assoc.clone(),
                    }));
                }
                if base == "task" && assoc == "Group" {
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::AsyncTaskGroup)));
                }
            }
            if let [a, b, c] = path.as_slice()
                && a == "std"
                && b == "task"
                && c == "Group"
                && args.is_empty()
            {
                return Ok(types.intern(TyData::Opaque(OpaqueKind::AsyncTaskGroup)));
            }
            if let [name] = path.as_slice() {
                if name == "Self"
                    && let Some(st) = self_ty
                {
                    if !args.is_empty() {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Self` takes no type arguments",
                        ));
                    }
                    return Ok(st);
                }
                if let Some(i) = generics.iter().rposition(|g| g == name) {
                    if !args.is_empty() {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "a type parameter takes no arguments",
                        ));
                    }
                    return Ok(types.intern(TyData::Param(i as u32)));
                }
                if name == "c_void" {
                    return Err(diag::error(
                        diag::TYPE_MISMATCH,
                        t.span,
                        "`c_void` cannot be used by value; use a raw pointer such as `c_void^&` or `c_void~&`",
                    ));
                }
                if let Some(s) = scalar_type(name) {
                    if !args.is_empty() {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "a scalar type takes no arguments",
                        ));
                    }
                    return Ok(types.intern(s));
                }
                if name == "Pool" && lookup_item_in(modules, mod_by_path, from, path).is_none() {
                    let [ast::GenericArg::Type(elem)] = args.as_slice() else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Pool<T>` takes one type argument",
                        ));
                    };
                    let elem = rec!(elem)?;
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::Pool(elem))));
                }
                if name == "Cell" && lookup_item_in(modules, mod_by_path, from, path).is_none() {
                    let [ast::GenericArg::Type(elem)] = args.as_slice() else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Cell<T>` takes one type argument",
                        ));
                    };
                    let elem = rec!(elem)?;
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::Cell(elem))));
                }
                if name == "Key" && lookup_item_in(modules, mod_by_path, from, path).is_none() {
                    let region = match args.as_slice() {
                        [ast::GenericArg::Scope(scope_ref)] => {
                            scope_ref.as_single_name().and_then(|s| {
                                lifetimes
                                    .iter()
                                    .rposition(|l| l == s)
                                    .map(|i| i as u32)
                                    .or_else(|| {
                                        local_scopes
                                            .iter()
                                            .rev()
                                            .find(|ls| ls.name == s)
                                            .and_then(|ls| ls.region)
                                    })
                            })
                        }
                        [] => bare_scope.and_then(|b| b.scope),
                        _ => {
                            return Err(diag::error(
                                diag::TYPE_ARGUMENT,
                                t.span,
                                "`Key<@p>` takes one scope argument (e.g. `Key<@p>` or `Key<@self.live>`)",
                            ));
                        }
                    };
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::PoolKey(region))));
                }
                if name == "Vec" && lookup_item_in(modules, mod_by_path, from, path).is_none() {
                    let [ast::GenericArg::Type(elem)] = args.as_slice() else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Vec<T>` takes one type argument",
                        ));
                    };
                    let elem = rec!(elem)?;
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::Vec(elem))));
                }
                if name == "VecIntoIter"
                    && lookup_item_in(modules, mod_by_path, from, path).is_none()
                {
                    let [ast::GenericArg::Type(elem)] = args.as_slice() else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`VecIntoIter<T>` takes one type argument",
                        ));
                    };
                    let elem = rec!(elem)?;
                    return Ok(types.intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem))));
                }
                let is_builtin_box =
                    name == "Box" && lookup_item_in(modules, mod_by_path, from, path).is_none();
                if is_builtin_box {
                    let (inner_ast, ctx_ast) = match args.as_slice() {
                        [ast::GenericArg::Type(inner_ast)] => (inner_ast, None),
                        [
                            ast::GenericArg::Type(inner_ast),
                            ast::GenericArg::Type(ctx_ast),
                        ] => (inner_ast, Some(ctx_ast)),
                        _ => {
                            return Err(diag::error(
                                diag::TYPE_ARGUMENT,
                                t.span,
                                "`Box<dyn Trait[, Context]>` takes one or two type arguments",
                            ));
                        }
                    };
                    let inner = rec!(inner_ast)?;
                    let TyData::Dyn {
                        trait_ref: tr,
                        trait_args,
                        trait_regions,
                        assoc_bindings,
                    } = types.data(inner).clone()
                    else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Box<dyn Trait>` first argument must be a `dyn Trait` type",
                        ));
                    };
                    let context = match ctx_ast {
                        Some(c_ast) => Some(rec!(c_ast)?),
                        None => None,
                    };
                    return Ok(types.intern(TyData::BoxDyn {
                        trait_ref: tr,
                        trait_args,
                        trait_regions,
                        assoc_bindings,
                        context,
                    }));
                }
                if name == "Task" {
                    let [
                        ast::GenericArg::Scope(scope_ref),
                        ast::GenericArg::Type(res_ast),
                    ] = args.as_slice()
                    else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            "`Task<@s, T>` takes a scope argument `@s` and a result type `T`",
                        ));
                    };
                    let region = scope_ref.as_single_name().and_then(|s| {
                        lifetimes
                            .iter()
                            .rposition(|l| l == s)
                            .map(|i| i as u32)
                            .or_else(|| {
                                local_scopes
                                    .iter()
                                    .rev()
                                    .find(|ls| ls.name == s)
                                    .and_then(|ls| ls.region)
                            })
                    });
                    let result = rec!(res_ast)?;
                    return Ok(
                        types.intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }))
                    );
                }
                let is_builtin_mutex = (name == "Mutex"
                    || (name == "MutexGuard" && args.len() == 1))
                    && lookup_item_in(modules, mod_by_path, from, path).is_none();
                if is_builtin_mutex {
                    let [ast::GenericArg::Type(elem_ast)] = args.as_slice() else {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            format!("`{name}<T>` takes one type argument"),
                        ));
                    };
                    let elem = rec!(elem_ast)?;
                    return match name.as_str() {
                        "Mutex" => Ok(types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)))),
                        _ => Ok(types.intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)))),
                    };
                }
            }
            match lookup_item_in(modules, mod_by_path, from, path) {
                Some(ItemRef::Adt(adt)) => {
                    let mut tys = Vec::new();
                    let mut regions = Vec::new();
                    let mut scope_addrs = Vec::new();
                    for a in args {
                        match a {
                            ast::GenericArg::Type(t) => tys.push(rec!(t)?),
                            ast::GenericArg::Scope(scope_ref) => {
                                let (r, addr) = resolve_scope_ref(
                                    scope_ref,
                                    lifetimes,
                                    bare_scope,
                                    local_scopes,
                                );
                                regions.push(r);
                                scope_addrs.push(addr);
                            }
                            ast::GenericArg::Const(expr) => {
                                if let Some(n) = eval_const_u32(expr, from, modules, mod_by_path) {
                                    tys.push(types.intern(TyData::ConstU32(n)));
                                } else if let ast::ExprKind::Name(cname) = &expr.kind
                                    && let Some(idx) = generics.iter().rposition(|g| g == cname)
                                {
                                    tys.push(types.intern(TyData::ConstParam(idx as u32)));
                                } else {
                                    return Err(diag::error(
                                        diag::ARRAY_LENGTH,
                                        expr.span,
                                        "const generic argument must be a compile-time usize constant",
                                    ));
                                }
                            }
                            ast::GenericArg::AssociatedBinding(_) => {
                                return Err(diag::unsupported(
                                    "non-type generic arguments",
                                    t.span,
                                ));
                            }
                        }
                    }
                    if adt_implicit_scope
                        .get(adt.0 as usize)
                        .copied()
                        .unwrap_or(false)
                        && regions.is_empty()
                    {
                        if let Some(bs) = bare_scope {
                            regions.push(bs.scope);
                            scope_addrs.push(bs.addr);
                        } else {
                            regions.push(None);
                            scope_addrs.push(ScopeAddrSpec::NATIVE);
                        }
                    }
                    let adt_ty = types.intern_adt_scoped(adt, tys, regions, scope_addrs);
                    Ok(adt_ty)
                }
                Some(ItemRef::TypeAlias(ta_mod, ta_idx)) => {
                    let (arity, target) = modules[ta_mod.0 as usize].type_aliases[ta_idx as usize];
                    let mut tys = Vec::new();
                    for a in args {
                        match a {
                            ast::GenericArg::Type(t) => tys.push(rec!(t)?),
                            ast::GenericArg::Scope(_) => {}
                            ast::GenericArg::Const(expr) => {
                                if let Some(n) = eval_const_u32(expr, from, modules, mod_by_path) {
                                    tys.push(types.intern(TyData::ConstU32(n)));
                                } else if let ast::ExprKind::Name(cname) = &expr.kind
                                    && let Some(idx) = generics.iter().rposition(|g| g == cname)
                                {
                                    tys.push(types.intern(TyData::ConstParam(idx as u32)));
                                } else {
                                    return Err(diag::error(
                                        diag::ARRAY_LENGTH,
                                        expr.span,
                                        "const generic argument must be a compile-time usize constant",
                                    ));
                                }
                            }
                            ast::GenericArg::AssociatedBinding(_) => {
                                return Err(diag::unsupported(
                                    "non-type generic arguments",
                                    t.span,
                                ));
                            }
                        }
                    }
                    if tys.len() != arity {
                        return Err(diag::error(
                            diag::TYPE_ARGUMENT,
                            t.span,
                            format!(
                                "type alias expects {arity} type argument(s), found {}",
                                tys.len()
                            ),
                        ));
                    }
                    Ok(if tys.is_empty() {
                        target
                    } else {
                        types.subst(target, &tys)
                    })
                }
                Some(
                    ItemRef::Fn(_) | ItemRef::Foreign(_) | ItemRef::Trait(_) | ItemRef::Const(_),
                ) => Err(diag::error(
                    diag::NAME_UNRESOLVED,
                    t.span,
                    format!("`{}` is not a type", path.join(".")),
                )
                .with_reason("not_a_type")
                .with_origin(zil_base::DiagnosticOrigin::RootCause)),
                None => {
                    if let Some(private_item) =
                        lookup_private_item_in(modules, mod_by_path, from, path)
                    {
                        let kind = match private_item {
                            ItemRef::Adt(_) => "type",
                            ItemRef::TypeAlias(_, _) => "type alias",
                            ItemRef::Trait(_) => "trait",
                            ItemRef::Fn(_) => "function",
                            ItemRef::Foreign(_) => "extern function",
                            ItemRef::Const(_) => "constant",
                        };
                        return Err(diag::error(
                            "E-VISIBILITY",
                            t.span,
                            format!("{kind} `{}` is private", path.join(".")),
                        )
                        .with_reason("private_item")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause)
                        .with_note(format!(
                            "mark `{}` as `pub` in its defining module to access it here",
                            path.last().map(String::as_str).unwrap_or("")
                        )));
                    }
                    Err(diag::error(
                        diag::NAME_UNRESOLVED,
                        t.span,
                        format!("unknown type `{}`", path.join(".")),
                    )
                    .with_reason("unknown_type")
                    .with_origin(zil_base::DiagnosticOrigin::RootCause))
                }
            }
        }
        ast::TypeKind::Tuple(items) => {
            if items.is_empty() {
                return Ok(types.unit());
            }
            let mut tys = Vec::new();
            for i in items {
                tys.push(rec!(i)?);
            }
            Ok(types.intern(TyData::Tuple(tys)))
        }
        ast::TypeKind::Group(inner) => resolve_type_full_ext(
            inner,
            from,
            generics,
            lifetimes,
            modules,
            mod_by_path,
            adt_kinds,
            adt_implicit_scope,
            self_ty,
            owner_fn,
            bare_scope,
            local_scopes,
            anon_map,
            opaque_bounds_out,
            types,
        ),
        ast::TypeKind::Array { element, length } => {
            let element = rec!(element)?;
            let Some(length) = length else {
                return Ok(types.intern(TyData::Slice(element)));
            };
            let mut unwrapped = length;
            while let ast::ExprKind::Group(inner) = &unwrapped.kind {
                unwrapped = inner;
            }
            if let ast::ExprKind::Name(cname) = &unwrapped.kind
                && let Some(idx) = generics.iter().rposition(|g| g == cname)
            {
                let len_ty = types.intern(TyData::ConstParam(idx as u32));
                return Ok(types.intern(TyData::ArrayConst {
                    element,
                    length: len_ty,
                }));
            }
            let n = eval_const_u32(length, from, modules, mod_by_path);
            if let Some(length) = n {
                return Ok(types.intern(TyData::Array { element, length }));
            }
            Err(diag::error(
                diag::ARRAY_LENGTH,
                t.span,
                "array length must be a usize literal or const generic parameter",
            ))
        }
        ast::TypeKind::Ref {
            ty: inner,
            unique,
            source,
        } => {
            let pointee = rec!(inner)?;
            let region = source
                .as_ref()
                .and_then(|s| s.as_single_name())
                .and_then(|lt| {
                    let name = lt.strip_prefix('\'').unwrap_or(lt);
                    lifetimes.iter().rposition(|r| r == name).map(|i| i as u32)
                });
            Ok(types.intern(TyData::Ref {
                region,
                mutable: *unique,
                pointee,
            }))
        }
        ast::TypeKind::ScopePtr { ty, scope } => {
            let (resolved_scope, resolved_addr) = match scope {
                Some(scope_ref) => {
                    resolve_scope_ref(scope_ref, lifetimes, bare_scope, local_scopes)
                }
                None => bare_scope
                    .map(|b| (b.scope, b.addr))
                    .unwrap_or((None, ScopeAddrSpec::NATIVE)),
            };
            let inner_bare = Some(BareScopeDefault {
                scope: resolved_scope,
                addr: resolved_addr,
            });
            let pointee = rec!(ty, inner_bare)?;
            Ok(types.intern(TyData::ScopePtr {
                scope: resolved_scope,
                addr: resolved_addr,
                pointee,
            }))
        }
        ast::TypeKind::RawPtr { write, ty } => {
            let pointee = if let ast::TypeKind::Named { path, args } = &ty.kind
                && path.as_slice() == ["c_void"]
                && args.is_empty()
            {
                types.intern(TyData::Opaque(OpaqueKind::CVoid))
            } else {
                rec!(ty)?
            };
            Ok(types.intern(TyData::RawPtr {
                write: *write,
                pointee,
            }))
        }
        ast::TypeKind::Function {
            params,
            result,
            contract,
        } => {
            let mut requires_trust = false;
            let mut sync_only = false;
            if let Some(c) = contract {
                for item in &c.items {
                    match item {
                        ast::ContractItem::Trust(_) => requires_trust = true,
                        ast::ContractItem::Sync(_) => sync_only = true,
                        ast::ContractItem::Access(access) => {
                            if let ast::AccessTarget::Scope(sr) = &access.scope {
                                let valid = sr
                                    .as_single_name()
                                    .is_some_and(|n| lifetimes.iter().any(|r| r == n));
                                if !valid {
                                    return Err(diag::error(
                                        diag::NAME_UNRESOLVED,
                                        access.span,
                                        "unknown scope parameter in function type `with` contract",
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let mut ps = Vec::with_capacity(params.len());
            for p in params {
                ps.push(rec!(p)?);
            }
            let r = rec!(result)?;
            Ok(types.intern(TyData::FnPtr {
                params: ps,
                result: r,
                requires_trust,
                sync_only,
            }))
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            let err = rec!(err)?;
            let ok = rec!(ok)?;
            Ok(types.intern(TyData::ErrorUnion { ok, err }))
        }
        ast::TypeKind::ForeignFunction {
            abi,
            params,
            result,
        } => {
            if abi.trim_matches('"') != "C" {
                return Err(diag::error(
                    diag::FFI_DECLARATION,
                    t.span,
                    format!("unsupported extern ABI `{abi}`; only \"C\" is supported"),
                ));
            }
            let mut ps = Vec::with_capacity(params.len());
            for p in params {
                ps.push(rec!(p)?);
            }
            let r = rec!(result)?;
            Ok(types.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                params: ps,
                result: r,
            })))
        }
        ast::TypeKind::Optional { ty: inner } => {
            let elem = rec!(inner)?;
            Ok(types.intern_adt(AdtRef(0), vec![elem], Vec::new()))
        }
        ast::TypeKind::Relaxed(_) => Err(diag::error(
            diag::GENERIC_BOUND,
            t.span,
            "`?Trait` relaxed bounds are only allowed in generic parameter or `where` bounds",
        )),
        ast::TypeKind::Union(members) => {
            let mut resolved = Vec::with_capacity(members.len());
            for m in members {
                resolved.push(rec!(m)?);
            }
            match types.make_union(resolved) {
                Ok(ty) => Ok(ty),
                Err(crate::ty::UnionError::TooFew) => Err(diag::error(
                    diag::TYPE_MISMATCH,
                    t.span,
                    "anonymous union requires at least two distinct member types",
                )),
                Err(crate::ty::UnionError::Duplicate(_)) => Err(diag::error(
                    diag::TYPE_MISMATCH,
                    t.span,
                    "anonymous union contains duplicate member types",
                )),
            }
        }
        ast::TypeKind::Dyn {
            path,
            args,
            bindings,
        } => {
            if path.len() == 1
                && matches!(path[0].as_str(), "Fn^" | "Fn~" | "Fn")
                && bindings.is_empty()
                && let [
                    ast::GenericArg::Type(params_ty),
                    ast::GenericArg::Type(result_ty),
                ] = args.as_slice()
            {
                let kind = match path[0].as_str() {
                    "Fn^" => ClosureKind::Fn,
                    "Fn~" => ClosureKind::FnMut,
                    "Fn" => ClosureKind::FnOnce,
                    _ => unreachable!(),
                };
                let mut params = Vec::new();
                if let ast::TypeKind::Tuple(elems) = &params_ty.kind {
                    for elem in elems {
                        params.push(rec!(elem)?);
                    }
                } else {
                    params.push(rec!(params_ty)?);
                }
                let result = rec!(result_ty)?;
                return Ok(types.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                }));
            }
            if let Some(ItemRef::Trait(tr)) = lookup_item_in(modules, mod_by_path, from, path) {
                let mut trait_args = Vec::new();
                let mut trait_regions = Vec::new();
                let mut assoc_bindings = Vec::new();
                for a in args {
                    match a {
                        ast::GenericArg::Type(arg_ty) => {
                            trait_args.push(rec!(arg_ty)?);
                        }
                        ast::GenericArg::AssociatedBinding(binding) => match &binding.kind {
                            ast::DynBindingKind::Type { member, value } if member.len() == 1 => {
                                let val_ty = rec!(value)?;
                                assoc_bindings.push((member[0].clone(), val_ty));
                            }
                            ast::DynBindingKind::Type { .. }
                            | ast::DynBindingKind::Constant { .. }
                            | ast::DynBindingKind::Method { .. } => {
                                return Err(diag::unsupported(
                                    "unsupported associated binding in `dyn` type",
                                    binding.span,
                                ));
                            }
                        },
                        ast::GenericArg::Scope(scope_ref) => {
                            let (r, _addr) =
                                resolve_scope_ref(scope_ref, lifetimes, bare_scope, local_scopes);
                            trait_regions.push(r);
                        }
                        ast::GenericArg::Const(_) => {
                            return Err(diag::unsupported(
                                "const generic argument in `dyn` type",
                                t.span,
                            ));
                        }
                    }
                }
                for binding in bindings {
                    match &binding.kind {
                        ast::DynBindingKind::Type { member, value } if member.len() == 1 => {
                            let val_ty = rec!(value)?;
                            assoc_bindings.push((member[0].clone(), val_ty));
                        }
                        ast::DynBindingKind::Type { .. }
                        | ast::DynBindingKind::Constant { .. }
                        | ast::DynBindingKind::Method { .. } => {
                            return Err(diag::unsupported(
                                "unsupported binding in `dyn` type",
                                binding.span,
                            ));
                        }
                    }
                }
                assoc_bindings.sort_by(|a, b| a.0.cmp(&b.0));
                Ok(types.intern(TyData::Dyn {
                    trait_ref: tr,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                }))
            } else {
                Err(diag::error(
                    diag::NAME_UNRESOLVED,
                    t.span,
                    format!("unknown trait `{}` in `dyn` type", path.join(".")),
                ))
            }
        }
        ast::TypeKind::ForScope { .. } => Err(diag::unsupported("higher-ranked scopes", t.span)),
        ast::TypeKind::Callable { .. } => Err(diag::error(
            "E-CALLABLE-POS",
            t.span,
            "callable protocol `Fn^`/`Fn~`/`Fn` must be used as a generic bound or prefixed with `#` or `dyn`",
        )),
        ast::TypeKind::Wildcard => Err(diag::error(
            diag::GENERIC_BOUND,
            t.span,
            "wildcard type `_` is only allowed as a callable bound return type (`Fn~(A) -> _`)",
        )),
        ast::TypeKind::AnonymousBound(bounds) => {
            if let Some(&idx) = anon_map.get(&t.span) {
                return Ok(types.intern(TyData::Param(idx)));
            }
            let Some(owner) = owner_fn else {
                return Err(diag::error(
                    "E-ANON-BOUND-POS",
                    t.span,
                    "anonymous `#Trait` is only allowed in function/method parameters and return types",
                ));
            };
            let mut diags = Vec::new();
            let mut info = GenericInfo {
                name: "__opaque_return".to_owned(),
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
                    None,
                    from,
                    generics,
                    lifetimes,
                    modules,
                    mod_by_path,
                    adt_kinds,
                    self_ty,
                    types,
                    &mut diags,
                );
            }
            if let Some(d) = diags.into_iter().next() {
                return Err(d);
            }
            let owner_args = (0..generics.len() as u32)
                .map(|i| types.intern(TyData::Param(i)))
                .collect();
            if let Some((kind, params, result)) = info.callable {
                if !info.traits.is_empty() {
                    return Err(diag::unsupported(
                        "combining callable and trait bounds in opaque return type",
                        t.span,
                    ));
                }
                Ok(types.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs: Vec::new(),
                    owner_scope_eq: Vec::new(),
                    kind,
                    params,
                    result,
                }))
            } else {
                if let Some(slot) = opaque_bounds_out {
                    *slot = Some(info);
                }
                Ok(types.intern(TyData::OpaqueReturn { owner, owner_args }))
            }
        }
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
            Err(diag::unsupported("compile-time types", t.span))
        }
    }
}

pub(super) fn resolve_scope_ref(
    scope_ref: &ast::ScopeRef,
    lifetimes: &[String],
    bare_scope: Option<BareScopeDefault>,
    local_scopes: &[LocalScopeBinding],
) -> (Option<u32>, ScopeAddrSpec) {
    if let Some(name) = scope_ref.as_single_name() {
        if let Some(idx) = lifetimes.iter().rposition(|l| l == name) {
            return (Some(idx as u32), ScopeAddrSpec::Param(idx as u32));
        }
        if let Some(ls) = local_scopes.iter().rev().find(|ls| ls.name == name) {
            return (ls.region, ls.addr);
        }
        if name == "self"
            && let Some(b) = bare_scope
        {
            return (b.scope, b.addr);
        }
    }
    (None, ScopeAddrSpec::NATIVE)
}

/// Whether a type AST mentions an unbound bare `T@` or an ordinary struct/enum
/// carrying an implicit scope parameter without an explicit `@scope` argument.
pub(super) fn type_ast_needs_implicit_scope(
    t: &ast::TypeRef,
    from: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_implicit_scope: &[bool],
) -> bool {
    match &t.kind {
        ast::TypeKind::ScopePtr { scope: None, .. } => true,
        ast::TypeKind::ScopePtr { scope: Some(_), .. } => false,
        ast::TypeKind::Named { path, args } => {
            let has_scope_arg = args.iter().any(|a| matches!(a, ast::GenericArg::Scope(_)));
            if !has_scope_arg
                && let Some(ItemRef::Adt(adt)) = lookup_item_in(modules, mod_by_path, from, path)
                && adt_implicit_scope
                    .get(adt.0 as usize)
                    .copied()
                    .unwrap_or(false)
            {
                return true;
            }
            args.iter().any(|a| match a {
                ast::GenericArg::Type(sub) => type_ast_needs_implicit_scope(
                    sub,
                    from,
                    modules,
                    mod_by_path,
                    adt_implicit_scope,
                ),
                ast::GenericArg::Scope(_)
                | ast::GenericArg::Const(_)
                | ast::GenericArg::AssociatedBinding(_) => false,
            })
        }
        ast::TypeKind::Ref { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Group(ty)
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::Array { element: ty, .. } => {
            type_ast_needs_implicit_scope(ty, from, modules, mod_by_path, adt_implicit_scope)
        }
        ast::TypeKind::Tuple(tys)
        | ast::TypeKind::Union(tys)
        | ast::TypeKind::AnonymousBound(tys) => tys.iter().any(|sub| {
            type_ast_needs_implicit_scope(sub, from, modules, mod_by_path, adt_implicit_scope)
        }),
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ast_needs_implicit_scope(ok, from, modules, mod_by_path, adt_implicit_scope)
                || type_ast_needs_implicit_scope(
                    err,
                    from,
                    modules,
                    mod_by_path,
                    adt_implicit_scope,
                )
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

pub(super) fn fn_sig_needs_implicit_scope(
    f: &ast::Function,
    from: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_implicit_scope: &[bool],
) -> bool {
    f.params.iter().any(|p| {
        type_ast_needs_implicit_scope(&p.ty, from, modules, mod_by_path, adt_implicit_scope)
    }) || f.return_type.as_ref().is_some_and(|rt| {
        type_ast_needs_implicit_scope(rt, from, modules, mod_by_path, adt_implicit_scope)
    })
}

/// Identifies the unique result-only scope parameter of a function (`zil_scope.md §6.2`),
/// e.g. `fn ring() -> Node@` or `fn chain<@r>(n: i32) -> Node@r?`.
pub(super) fn detect_result_scope_param(
    params: &[ParamInfo],
    generics: &[GenericInfo],
    result: Ty,
    implicit_result_scope: Option<u32>,
    types: &Types,
) -> Option<u32> {
    let mut param_scope_ptrs = HashSet::new();
    let mut seen_params = HashSet::new();
    for p in params {
        collect_scope_ptr_regions_only_with_generics(
            p.ty,
            generics,
            types,
            &mut param_scope_ptrs,
            &mut seen_params,
        );
    }
    let mut ret_scope_ptrs = HashSet::new();
    let mut seen_ret_params = HashSet::new();
    collect_scope_ptr_regions_only_with_generics(
        result,
        &[],
        types,
        &mut ret_scope_ptrs,
        &mut seen_ret_params,
    );
    let result_only: Vec<u32> = ret_scope_ptrs
        .into_iter()
        .filter(|r| !param_scope_ptrs.contains(r))
        .collect();
    if result_only.len() == 1 {
        return Some(result_only[0]);
    }
    if let Some(r) = implicit_result_scope
        && !param_scope_ptrs.contains(&r)
    {
        return Some(r);
    }
    None
}

/// Collects ONLY scope parameters appearing directly as `TyData::ScopePtr { scope: Some(r), .. }`
/// (distinct from borrow-only sources `T^r`, per `zil_scope.md §12 L524`), traversing callable
/// types and generic callable/trait bounds when `generics` is provided.
pub(super) fn collect_scope_ptr_regions_only_with_generics(
    ty: Ty,
    generics: &[GenericInfo],
    types: &Types,
    out: &mut HashSet<u32>,
    seen_params: &mut HashSet<u32>,
) {
    let ty = types.shallow(ty);
    match types.data(ty) {
        TyData::ScopePtr { scope, pointee, .. } => {
            if let Some(r) = scope {
                out.insert(*r);
            }
            collect_scope_ptr_regions_only_with_generics(
                *pointee,
                generics,
                types,
                out,
                seen_params,
            );
        }
        TyData::Adt { args, .. } => {
            for &a in args {
                collect_scope_ptr_regions_only_with_generics(a, generics, types, out, seen_params);
            }
        }
        TyData::Tuple(xs) | TyData::Union { members: xs, .. } => {
            for &x in xs {
                collect_scope_ptr_regions_only_with_generics(x, generics, types, out, seen_params);
            }
        }
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element)
        | TyData::Ref {
            pointee: element, ..
        }
        | TyData::RawPtr {
            pointee: element, ..
        } => collect_scope_ptr_regions_only_with_generics(
            *element,
            generics,
            types,
            out,
            seen_params,
        ),
        TyData::ErrorUnion { ok, err } => {
            collect_scope_ptr_regions_only_with_generics(*ok, generics, types, out, seen_params);
            collect_scope_ptr_regions_only_with_generics(*err, generics, types, out, seen_params);
        }
        TyData::Opaque(
            OpaqueKind::Mutex(e)
            | OpaqueKind::MutexGuard(e)
            | OpaqueKind::Pool(e)
            | OpaqueKind::Vec(e)
            | OpaqueKind::VecIntoIter(e)
            | OpaqueKind::Cell(e)
            | OpaqueKind::AsyncTask { result: e, .. }
            | OpaqueKind::AsyncTaskReservation { result: e, .. },
        ) => collect_scope_ptr_regions_only_with_generics(*e, generics, types, out, seen_params),
        TyData::Param(idx) => {
            if seen_params.insert(*idx)
                && let Some(g) = generics.get(*idx as usize)
            {
                if let Some((_, wp, wr)) = &g.callable {
                    for &pt in wp {
                        collect_scope_ptr_regions_only_with_generics(
                            pt,
                            generics,
                            types,
                            out,
                            seen_params,
                        );
                    }
                    collect_scope_ptr_regions_only_with_generics(
                        *wr,
                        generics,
                        types,
                        out,
                        seen_params,
                    );
                }
                for tb in &g.traits {
                    for &ta in &tb.trait_args {
                        collect_scope_ptr_regions_only_with_generics(
                            ta,
                            generics,
                            types,
                            out,
                            seen_params,
                        );
                    }
                    for &(_, aty) in &tb.assoc_bindings {
                        collect_scope_ptr_regions_only_with_generics(
                            aty,
                            generics,
                            types,
                            out,
                            seen_params,
                        );
                    }
                }
            }
        }
        TyData::FnPtr { params, result, .. }
        | TyData::Closure { params, result, .. }
        | TyData::ImplCallable { params, result, .. }
        | TyData::DynCallable { params, result, .. } => {
            for &pt in params {
                collect_scope_ptr_regions_only_with_generics(pt, generics, types, out, seen_params);
            }
            collect_scope_ptr_regions_only_with_generics(
                *result,
                generics,
                types,
                out,
                seen_params,
            );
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
            for &ta in trait_args {
                collect_scope_ptr_regions_only_with_generics(ta, generics, types, out, seen_params);
            }
            for &(_, aty) in assoc_bindings {
                collect_scope_ptr_regions_only_with_generics(
                    aty,
                    generics,
                    types,
                    out,
                    seen_params,
                );
            }
        }
        TyData::Opaque(
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::ForeignCallback { .. }
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::PoolKey(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup,
        )
        | TyData::OpaqueReturn { .. }
        | TyData::Assoc { .. }
        | TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::SelfParam
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => {}
    }
}

/// Computes `FnDecl.placing_scope_params` across all functions in the program
/// (fixed-point over direct placements `x@r`/`x@h`/`try_place(r, x)`, result-only
/// scope parameters, `with @r{..., @}` contracts, and calls to placing functions).
pub(super) fn compute_fn_placing_scopes(items: &mut Items<'_>, types: &Types) {
    let fn_count = items.fns.len();
    let mut placing: Vec<HashSet<u32>> = vec![HashSet::new(); fn_count];

    for (fi, decl) in items.fns.iter().enumerate() {
        // 1. Result-only scope parameter always receives placement permission.
        if let Some(r) = decl.result_scope_param {
            placing[fi].insert(r);
        }
        // 2. Explicit `with @r{..., @}` / `with @r~` contracts.
        for clause in &decl.state_contracts {
            if let zil_ir::body::StateContractClause::ScopeAccess(sc) = clause
                && sc.place
            {
                placing[fi].insert(sc.scope_region);
            }
        }
        // 3. Direct placement expressions `x@target` / `try_place(target, x)` in body AST.
        let mut param_scope_map: HashMap<&str, u32> = HashMap::new();
        for (ri, rname) in decl.region_params.iter().enumerate() {
            param_scope_map.insert(rname.as_str(), ri as u32);
        }
        for p in &decl.params {
            if let TyData::ScopePtr {
                scope: Some(ri), ..
            } = *types.data(types.shallow(p.ty))
            {
                param_scope_map.insert(p.name.as_str(), ri);
            }
        }
        let mut direct_targets: Vec<Option<String>> = Vec::new();
        match &decl.ast.body {
            ast::FunctionBody::Block(b) => collect_place_targets_block(b, &mut direct_targets),
            ast::FunctionBody::Expression(e) => collect_place_targets_expr(e, &mut direct_targets),
            ast::FunctionBody::Declaration => {}
        }
        for tgt in direct_targets {
            match tgt {
                None => {
                    if let Some(r) = decl.result_scope_param {
                        placing[fi].insert(r);
                    }
                }
                Some(name) => {
                    if let Some(&ri) = param_scope_map.get(name.as_str()) {
                        placing[fi].insert(ri);
                    }
                }
            }
        }
    }

    // 4. Fixed-point propagation across direct function/method calls: if `f` calls
    // a function `g` that places into one of `g`'s input-pointer scope parameters,
    // and `f` passes an identifier referencing a `ScopePtr { scope: Some(fr) }`
    // param of `f`, mark `fr` as placing in `f`.
    let mut fn_by_short_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (fi, decl) in items.fns.iter().enumerate() {
        let short = decl
            .name
            .rsplit("::")
            .next()
            .unwrap_or(&decl.name)
            .rsplit('.')
            .next()
            .unwrap_or(&decl.name)
            .to_string();
        fn_by_short_name.entry(short).or_default().push(fi);
    }

    loop {
        let mut changed = false;
        for fi in 0..fn_count {
            let decl = &items.fns[fi];
            let mut param_scope_map: HashMap<String, u32> = HashMap::new();
            for p in &decl.params {
                if let TyData::ScopePtr {
                    scope: Some(ri), ..
                } = *types.data(types.shallow(p.ty))
                {
                    param_scope_map.insert(p.name.clone(), ri);
                }
            }
            if param_scope_map.is_empty() {
                continue;
            }
            let mut calls: Vec<(String, Vec<String>)> = Vec::new();
            match &decl.ast.body {
                ast::FunctionBody::Block(b) => collect_calls_block(b, &mut calls),
                ast::FunctionBody::Expression(e) => collect_calls_expr(e, &mut calls),
                ast::FunctionBody::Declaration => {}
            }
            for (cname, arg_names) in calls {
                if let Some(cands) = fn_by_short_name.get(&cname) {
                    for &gi in cands {
                        if placing[gi].is_empty() {
                            continue;
                        }
                        let gdecl = &items.fns[gi];
                        for (arg_idx, aname) in arg_names.iter().enumerate() {
                            if let Some(&fr) = param_scope_map.get(aname)
                                && let Some(gp) = gdecl.params.get(arg_idx)
                                && let TyData::ScopePtr {
                                    scope: Some(gr), ..
                                } = *types.data(types.shallow(gp.ty))
                                && placing[gi].contains(&gr)
                                && placing[fi].insert(fr)
                            {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (fi, set) in placing.into_iter().enumerate() {
        let mut v: Vec<u32> = set.into_iter().collect();
        v.sort_unstable();
        items.fns[fi].placing_scope_params = v;
    }
}

/// Computes `FnDecl.task_scope_params` across all functions (`zil_async.md §4.2`).
/// A scope parameter `@s` becomes a task-scope parameter when the function body
/// contains `go@s ...` or forwards a call to another function whose return type
/// is `Task<@s, T>` and which requires `@s` as a task-scope parameter.
pub(super) fn compute_fn_task_scopes(items: &mut Items<'_>, types: &Types) {
    let fn_count = items.fns.len();
    let mut task_scopes: Vec<HashSet<u32>> = vec![HashSet::new(); fn_count];

    for (fi, decl) in items.fns.iter().enumerate() {
        if decl.region_params.is_empty() {
            continue;
        }
        let mut region_by_name: HashMap<&str, u32> = HashMap::new();
        for (ri, rname) in decl.region_params.iter().enumerate() {
            region_by_name.insert(rname.as_str(), ri as u32);
        }
        let mut go_targets: Vec<String> = Vec::new();
        match &decl.ast.body {
            ast::FunctionBody::Block(b) => collect_go_scope_targets_block(b, &mut go_targets),
            ast::FunctionBody::Expression(e) => collect_go_scope_targets_expr(e, &mut go_targets),
            ast::FunctionBody::Declaration => {}
        }
        for name in go_targets {
            if let Some(&ri) = region_by_name.get(name.as_str()) {
                task_scopes[fi].insert(ri);
            }
        }
    }

    // Fixed-point propagation for wrapper functions that forward `fn wrap<@s>(...) -> Task<@s, T>`.
    let mut fn_by_short_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (fi, decl) in items.fns.iter().enumerate() {
        let short = decl
            .name
            .rsplit("::")
            .next()
            .unwrap_or(&decl.name)
            .rsplit('.')
            .next()
            .unwrap_or(&decl.name)
            .to_string();
        fn_by_short_name.entry(short).or_default().push(fi);
    }
    loop {
        let mut changed = false;
        for fi in 0..fn_count {
            let decl = &items.fns[fi];
            let TyData::Opaque(OpaqueKind::AsyncTask {
                region: Some(ri), ..
            }) = types.data(types.shallow(decl.result))
            else {
                continue;
            };
            let ret_reg = *ri;
            if task_scopes[fi].contains(&ret_reg) {
                continue;
            }
            let mut calls: Vec<(String, Vec<String>)> = Vec::new();
            match &decl.ast.body {
                ast::FunctionBody::Block(b) => collect_calls_block(b, &mut calls),
                ast::FunctionBody::Expression(e) => collect_calls_expr(e, &mut calls),
                ast::FunctionBody::Declaration => {}
            }
            for (cname, _) in calls {
                if let Some(cands) = fn_by_short_name.get(&cname) {
                    for &gi in cands {
                        if !task_scopes[gi].is_empty() && task_scopes[fi].insert(ret_reg) {
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (fi, set) in task_scopes.into_iter().enumerate() {
        let mut v: Vec<u32> = set.into_iter().collect();
        v.sort_unstable();
        items.fns[fi].task_scope_params = v;
    }
}

fn collect_go_scope_targets_block(b: &ast::Block, out: &mut Vec<String>) {
    for s in &b.statements {
        collect_go_scope_targets_stmt(s, out);
    }
    if let Some(tail) = &b.tail {
        collect_go_scope_targets_expr(tail, out);
    }
}

fn collect_go_scope_targets_cond(c: &ast::Condition, out: &mut Vec<String>) {
    match c {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_go_scope_targets_expr(e, out)
        }
    }
}

fn collect_go_scope_targets_stmt(s: &ast::Stmt, out: &mut Vec<String>) {
    match &s.kind {
        ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Discard(value)
        | ast::StmtKind::Expression { expr: value, .. } => {
            collect_go_scope_targets_expr(value, out)
        }
        ast::StmtKind::Defer(blk) => collect_go_scope_targets_block(blk, out),
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::CoalesceAssign { target, value }
        | ast::StmtKind::XorAssign { target, value } => {
            collect_go_scope_targets_expr(target, out);
            collect_go_scope_targets_expr(value, out);
        }
    }
}

fn collect_go_scope_targets_expr(e: &ast::Expr, out: &mut Vec<String>) {
    match &e.kind {
        ast::ExprKind::Go { scope, body } => {
            if let Some(sr) = scope
                && let Some(name) = sr.as_single_name()
            {
                out.push(name.to_string());
            }
            match body {
                ast::GoBody::Expr(inner) => collect_go_scope_targets_expr(inner, out),
                ast::GoBody::Block(b) => collect_go_scope_targets_block(b, out),
            }
        }
        ast::ExprKind::Block { block, .. }
        | ast::ExprKind::Unsafe(block)
        | ast::ExprKind::Loop { body: block, .. }
        | ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::SerialBlock { body: block, .. } => {
            collect_go_scope_targets_block(block, out)
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_go_scope_targets_cond(condition, out);
            collect_go_scope_targets_block(then_body, out);
            if let Some(eb) = else_body {
                collect_go_scope_targets_expr(eb, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            collect_go_scope_targets_cond(condition, out);
            collect_go_scope_targets_block(body, out);
        }
        ast::ExprKind::For { iterable, body, .. } => {
            collect_go_scope_targets_expr(iterable, out);
            collect_go_scope_targets_block(body, out);
        }
        ast::ExprKind::Select { arms } => {
            for arm in arms {
                collect_go_scope_targets_expr(&arm.candidate, out);
                collect_go_scope_targets_expr(&arm.handler, out);
            }
        }
        ast::ExprKind::Match { value, arms } => {
            collect_go_scope_targets_expr(value, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_go_scope_targets_expr(g, out);
                }
                collect_go_scope_targets_expr(&a.body, out);
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            collect_go_scope_targets_expr(callee, out);
            for a in arguments {
                collect_go_scope_targets_expr(&a.value, out);
            }
        }
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        } => {
            collect_go_scope_targets_expr(left, out);
            collect_go_scope_targets_expr(right, out);
        }
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Ascribed { value: inner, .. }
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::NumericCast { expr: inner, .. }
        | ast::ExprKind::AddrOf { expr: inner, .. }
        | ast::ExprKind::Propagate { expr: inner }
        | ast::ExprKind::Place { expr: inner, .. }
        | ast::ExprKind::Member { object: inner, .. }
        | ast::ExprKind::TypeApply { callee: inner, .. }
        | ast::ExprKind::Return(Some(inner))
        | ast::ExprKind::Break {
            value: Some(inner), ..
        } => collect_go_scope_targets_expr(inner, out),
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_go_scope_targets_expr(object, out);
            if let Some(s) = start {
                collect_go_scope_targets_expr(s, out);
            }
            if let Some(en) = end {
                collect_go_scope_targets_expr(en, out);
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_go_scope_targets_expr(expr, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_go_scope_targets_expr(&a.value, out);
                        }
                    }
                    ast::ChainStep::Index { index, .. } => {
                        collect_go_scope_targets_expr(index, out)
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_go_scope_targets_expr(s, out);
                        }
                        if let Some(en) = end {
                            collect_go_scope_targets_expr(en, out);
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                collect_go_scope_targets_expr(x, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_go_scope_targets_expr(value, out);
            collect_go_scope_targets_expr(length, out);
        }
        ast::ExprKind::Record { fields, .. } => {
            for f in fields {
                if let Some(v) = &f.value {
                    collect_go_scope_targets_expr(v, out);
                }
            }
        }
        ast::ExprKind::Closure { .. }
        | ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Return(None)
        | ast::ExprKind::Break { value: None, .. }
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

pub(super) fn collect_place_targets_stmt(s: &ast::Stmt, out: &mut Vec<Option<String>>) {
    match &s.kind {
        ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Discard(value)
        | ast::StmtKind::Expression { expr: value, .. } => collect_place_targets_expr(value, out),
        ast::StmtKind::Defer(blk) => collect_place_targets_block(blk, out),
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::CoalesceAssign { target, value }
        | ast::StmtKind::XorAssign { target, value } => {
            collect_place_targets_expr(target, out);
            collect_place_targets_expr(value, out);
        }
    }
}

pub(super) fn collect_place_targets_block(b: &ast::Block, out: &mut Vec<Option<String>>) {
    for s in &b.statements {
        collect_place_targets_stmt(s, out);
    }
    if let Some(tail) = &b.tail {
        collect_place_targets_expr(tail, out);
    }
}

pub(super) fn collect_place_targets_cond(c: &ast::Condition, out: &mut Vec<Option<String>>) {
    match c {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_place_targets_expr(e, out)
        }
    }
}

pub(super) fn collect_place_targets_expr(e: &ast::Expr, out: &mut Vec<Option<String>>) {
    match &e.kind {
        ast::ExprKind::Place { expr, scope } => {
            out.push(
                scope
                    .as_ref()
                    .and_then(|s| s.as_single_name().map(str::to_string)),
            );
            collect_place_targets_expr(expr, out);
        }
        ast::ExprKind::Call { callee, arguments } => {
            if let ast::ExprKind::Name(n) = &callee.kind
                && n == "try_place"
                && let Some(first) = arguments.first()
                && let ast::ExprKind::Name(tgt) = &first.value.kind
            {
                out.push(Some(tgt.clone()));
            }
            collect_place_targets_expr(callee, out);
            for a in arguments {
                collect_place_targets_expr(&a.value, out);
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_place_targets_expr(expr, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Place { scope, .. } => {
                        out.push(
                            scope
                                .as_ref()
                                .and_then(|s| s.as_single_name().map(str::to_string)),
                        );
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_place_targets_expr(&a.value, out);
                        }
                    }
                    ast::ChainStep::Index { index, .. } => collect_place_targets_expr(index, out),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_place_targets_expr(s, out);
                        }
                        if let Some(en) = end {
                            collect_place_targets_expr(en, out);
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. } => {}
                }
            }
        }
        ast::ExprKind::Block { block, .. }
        | ast::ExprKind::Unsafe(block)
        | ast::ExprKind::Loop { body: block, .. }
        | ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block } => collect_place_targets_block(block, out),
        ast::ExprKind::SerialBlock { scope, body } => {
            if let Some(name) = scope.as_single_name() {
                out.push(Some(name.to_string()));
            }
            collect_place_targets_block(body, out);
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_place_targets_cond(condition, out);
            collect_place_targets_block(then_body, out);
            if let Some(eb) = else_body {
                collect_place_targets_expr(eb, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            collect_place_targets_cond(condition, out);
            collect_place_targets_block(body, out);
        }
        ast::ExprKind::For { iterable, body, .. } => {
            collect_place_targets_expr(iterable, out);
            collect_place_targets_block(body, out);
        }
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Ascribed { value: inner, .. }
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::NumericCast { expr: inner, .. }
        | ast::ExprKind::AddrOf { expr: inner, .. }
        | ast::ExprKind::Propagate { expr: inner }
        | ast::ExprKind::Member { object: inner, .. }
        | ast::ExprKind::TypeApply { callee: inner, .. }
        | ast::ExprKind::Return(Some(inner))
        | ast::ExprKind::Break {
            value: Some(inner), ..
        } => collect_place_targets_expr(inner, out),
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => {
            collect_place_targets_expr(left, out);
            collect_place_targets_expr(right, out);
        }
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_place_targets_expr(object, out);
            if let Some(s) = start {
                collect_place_targets_expr(s, out);
            }
            if let Some(en) = end {
                collect_place_targets_expr(en, out);
            }
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                collect_place_targets_expr(x, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_place_targets_expr(value, out);
            collect_place_targets_expr(length, out);
        }
        ast::ExprKind::Record { base, fields, .. } => {
            if let Some(b) = base {
                collect_place_targets_expr(b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_place_targets_expr(v, out);
                }
            }
        }
        ast::ExprKind::Closure { body, .. } => collect_place_targets_expr(body, out),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(e) => collect_place_targets_expr(e, out),
            ast::GoBody::Block(blk) => collect_place_targets_block(blk, out),
        },
        ast::ExprKind::Select { arms } => {
            for a in arms {
                collect_place_targets_expr(&a.candidate, out);
                collect_place_targets_expr(&a.handler, out);
            }
        }
        ast::ExprKind::Match { value, arms } => {
            collect_place_targets_expr(value, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_place_targets_expr(g, out);
                }
                collect_place_targets_expr(&a.body, out);
            }
        }
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Return(None)
        | ast::ExprKind::Break { value: None, .. }
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

pub(super) fn collect_calls_stmt(s: &ast::Stmt, out: &mut Vec<(String, Vec<String>)>) {
    match &s.kind {
        ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Discard(value)
        | ast::StmtKind::Expression { expr: value, .. } => collect_calls_expr(value, out),
        ast::StmtKind::Defer(blk) => collect_calls_block(blk, out),
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::CoalesceAssign { target, value }
        | ast::StmtKind::XorAssign { target, value } => {
            collect_calls_expr(target, out);
            collect_calls_expr(value, out);
        }
    }
}

pub(super) fn collect_calls_block(b: &ast::Block, out: &mut Vec<(String, Vec<String>)>) {
    for s in &b.statements {
        collect_calls_stmt(s, out);
    }
    if let Some(tail) = &b.tail {
        collect_calls_expr(tail, out);
    }
}

pub(super) fn collect_calls_expr(e: &ast::Expr, out: &mut Vec<(String, Vec<String>)>) {
    match &e.kind {
        ast::ExprKind::Call { callee, arguments } => {
            let mut arg_names = Vec::new();
            let cname = if let ast::ExprKind::Name(n) = &callee.kind {
                Some(n.clone())
            } else if let ast::ExprKind::Member {
                object,
                member: ast::MemberName::Name(m),
            } = &callee.kind
            {
                if let ast::ExprKind::Name(recv) = &object.kind {
                    arg_names.push(recv.clone());
                } else {
                    arg_names.push(String::new());
                }
                Some(m.clone())
            } else {
                None
            };
            if let Some(name) = cname {
                for a in arguments {
                    if let ast::ExprKind::Name(an) = &a.value.kind {
                        arg_names.push(an.clone());
                    } else {
                        arg_names.push(String::new());
                    }
                }
                out.push((name, arg_names));
            }
            collect_calls_expr(callee, out);
            for a in arguments {
                collect_calls_expr(&a.value, out);
            }
        }
        ast::ExprKind::Block { block, .. }
        | ast::ExprKind::Unsafe(block)
        | ast::ExprKind::Loop { body: block, .. }
        | ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::SerialBlock { body: block, .. } => collect_calls_block(block, out),
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            match condition.as_ref() {
                ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                    collect_calls_expr(e, out);
                }
            }
            collect_calls_block(then_body, out);
            if let Some(eb) = else_body {
                collect_calls_expr(eb, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            match condition.as_ref() {
                ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                    collect_calls_expr(e, out);
                }
            }
            collect_calls_block(body, out);
        }
        ast::ExprKind::For { iterable, body, .. } => {
            collect_calls_expr(iterable, out);
            collect_calls_block(body, out);
        }
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Place { expr: inner, .. }
        | ast::ExprKind::Propagate { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::NumericCast { expr: inner, .. }
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Member { object: inner, .. }
        | ast::ExprKind::Return(Some(inner))
        | ast::ExprKind::Break {
            value: Some(inner), ..
        } => collect_calls_expr(inner, out),
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        } => {
            collect_calls_expr(left, out);
            collect_calls_expr(right, out);
        }
        ast::ExprKind::Record { fields, .. } => {
            for f in fields {
                if let Some(v) = &f.value {
                    collect_calls_expr(v, out);
                }
            }
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                collect_calls_expr(x, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_calls_expr(value, out);
            collect_calls_expr(length, out);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_calls_expr(value, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_calls_expr(g, out);
                }
                collect_calls_expr(&a.body, out);
            }
        }
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Ascribed { .. }
        | ast::ExprKind::AddrOf { .. }
        | ast::ExprKind::OptionalChain { .. }
        | ast::ExprKind::Xor { .. }
        | ast::ExprKind::Pipeline { .. }
        | ast::ExprKind::TypeApply { .. }
        | ast::ExprKind::Index { .. }
        | ast::ExprKind::Slice { .. }
        | ast::ExprKind::Closure { .. }
        | ast::ExprKind::Go { .. }
        | ast::ExprKind::Select { .. }
        | ast::ExprKind::Return(None)
        | ast::ExprKind::Break { value: None, .. }
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

pub(super) fn eval_const_u32(
    expr: &ast::Expr,
    from: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
) -> Option<u32> {
    if let ast::ExprKind::Literal(ast::Literal::Integer(text)) = &expr.kind {
        crate::literal::parse_int(text).and_then(|(v, suffix)| match suffix {
            None | Some(IntTy::Usize) => u32::try_from(v).ok(),
            Some(_) => None,
        })
    } else if let ast::ExprKind::Group(inner) = &expr.kind {
        eval_const_u32(inner, from, modules, mod_by_path)
    } else if let ast::ExprKind::Name(name) = &expr.kind {
        modules[from.0 as usize].const_u32.get(name).copied()
    } else if let ast::ExprKind::Member {
        object,
        member: ast::MemberName::Name(name),
    } = &expr.kind
    {
        let mut segs = Vec::new();
        let mut cur = object.as_ref();
        loop {
            if let ast::ExprKind::Name(id) = &cur.kind {
                segs.push(id.clone());
                break;
            } else if let ast::ExprKind::Member {
                object: o,
                member: ast::MemberName::Name(n),
            } = &cur.kind
            {
                segs.push(n.clone());
                cur = o;
            } else {
                return None;
            }
        }
        segs.reverse();
        let scope = &modules[from.0 as usize];
        let target_mod = if segs.len() == 1 {
            scope.imports.get(&segs[0]).copied()
        } else {
            let joined = segs.join(".");
            scope.import_paths.get(&joined).copied().or_else(|| {
                (!scope.strict_imports)
                    .then(|| mod_by_path.get(&joined).copied())
                    .flatten()
            })
        }?;
        if target_mod != from && !modules[target_mod.0 as usize].publics.contains(name) {
            return None;
        }
        modules[target_mod.0 as usize].const_u32.get(name).copied()
    } else if let ast::ExprKind::Binary { op, left, right } = &expr.kind {
        let l = eval_const_u32(left, from, modules, mod_by_path)?;
        let r = eval_const_u32(right, from, modules, mod_by_path)?;
        if *op == ast::BinaryOp::Add {
            l.checked_add(r)
        } else if *op == ast::BinaryOp::Subtract {
            l.checked_sub(r)
        } else if *op == ast::BinaryOp::Multiply {
            l.checked_mul(r)
        } else if *op == ast::BinaryOp::Divide {
            l.checked_div(r)
        } else if *op == ast::BinaryOp::Remainder {
            l.checked_rem(r)
        } else {
            None
        }
    } else {
        None
    }
}
