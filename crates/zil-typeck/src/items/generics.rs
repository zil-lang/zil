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

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_callable_bound(
    b: &ast::TypeRef,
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
    let result = resolve_type_with_lifetimes(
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
    });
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
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
        }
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
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
        }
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
        info.callable = Some(c);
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
                methods.push(TraitMethodDecl {
                    name: f.name.clone(),
                    generics: m_generics,
                    region_params: m_lifetimes,
                    params,
                    result,
                    sync_only,
                    default_ast: if matches!(f.body, ast::FunctionBody::Declaration) {
                        None
                    } else {
                        Some(f)
                    },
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
