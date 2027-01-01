use super::*;

#[derive(Clone, Copy)]
pub(super) enum AdtAst<'a> {
    Aggregate(&'a ast::Aggregate, &'a [ast::Attribute], Span),
    Enum(&'a ast::EnumDecl, &'a [ast::Attribute], Span),
}

pub(super) fn parse_align_attr(
    attrs: &[ast::Attribute],
    mid: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    diags: &mut Vec<Diagnostic>,
) -> Option<u32> {
    let mut out = None;
    for attr in attrs {
        if attr.path.as_slice() == ["align"] {
            let valid = attr
                .arguments
                .first()
                .and_then(|e| eval_const_u32(e, mid, modules, mod_by_path))
                .filter(|&n| n > 0 && n.is_power_of_two() && n <= (1 << 29));
            if let Some(n) = valid {
                out = Some(out.map_or(n, |prev: u32| prev.max(n)));
            } else {
                diags.push(diag::error(
                    "E-ATTR-ALIGN",
                    attr.span,
                    "`#[align(N)]` requires a positive power-of-two byte alignment <= 536870912",
                ));
            }
        }
    }
    out
}

pub(crate) fn decode_attr_string(raw: &str) -> String {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn parse_must_use_attr(
    attrs: &[ast::Attribute],
    diags: &mut Vec<Diagnostic>,
) -> Option<Option<String>> {
    for attr in attrs {
        if attr.path.as_slice() == ["must_use"] {
            if let Some(raw) = &attr.string_value {
                return Some(Some(decode_attr_string(raw)));
            }
            if let Some(arg) = attr.arguments.first() {
                if let ast::ExprKind::Literal(ast::Literal::String(raw)) = &arg.kind {
                    return Some(Some(decode_attr_string(raw)));
                }
                diags.push(diag::error(
                    "E-PARSE-ATTRIBUTE-ARGUMENTS",
                    arg.span,
                    "`#[must_use(...)]` requires a string literal reason",
                ));
                return Some(None);
            }
            return Some(None);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_adt(
    mid: ModIdx,
    adt_ref: AdtRef,
    item: AdtAst<'_>,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adt_implicit_scope: &[bool],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> AdtDecl {
    let (name, kind, generics, attrs, scope_addr, span) = match item {
        AdtAst::Aggregate(a, attrs, span) => {
            let kind = match a.kind {
                ast::AggregateKind::Struct => AdtKind::Record,
            };
            (
                &a.name,
                kind,
                &a.generics,
                attrs,
                a.scope_addr.map(ast_scope_addr_to_ir),
                span,
            )
        }
        AdtAst::Enum(e, attrs, span) => (&e.name, AdtKind::Enum, &e.generics, attrs, None, span),
    };
    let min_align = parse_align_attr(attrs, mid, modules, mod_by_path, diags);
    let must_use = parse_must_use_attr(attrs, diags);
    let (generic_info, mut lifetimes) =
        type_generics(mid, generics, modules, mod_by_path, adt_kinds, types, diags);
    let implicit_scope_param = adt_implicit_scope
        .get(adt_ref.0 as usize)
        .copied()
        .unwrap_or(false);
    let bare_scope = if let Some(addr) = scope_addr {
        Some(BareScopeDefault {
            scope: None,
            addr: ScopeAddrSpec::Concrete(addr),
        })
    } else if implicit_scope_param {
        let r_idx = lifetimes.len() as u32;
        lifetimes.push("__implicit_scope".to_string());
        Some(BareScopeDefault {
            scope: Some(r_idx),
            addr: ScopeAddrSpec::Param(r_idx),
        })
    } else {
        None
    };
    let scope: Vec<String> = generic_info.iter().map(|g| g.name.clone()).collect();
    let mut resolve = |t: &ast::TypeRef, diags: &mut Vec<Diagnostic>, types: &mut Types| {
        resolve_type_full(
            t,
            mid,
            &scope,
            &lifetimes,
            modules,
            mod_by_path,
            adt_kinds,
            adt_implicit_scope,
            None,
            None,
            bare_scope,
            &[],
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        })
    };
    let fields_of =
        |fields: &[ast::Field],
         owner_kind: AdtKind,
         diags: &mut Vec<Diagnostic>,
         types: &mut Types,
         resolve: &mut dyn FnMut(&ast::TypeRef, &mut Vec<Diagnostic>, &mut Types) -> Ty|
         -> Vec<FieldDecl> {
            fn record_sr(sr: &ast::ScopeRef, out: &mut Vec<String>) {
                if sr.path.len() == 2 && sr.path[0] == "self" {
                    let target = &sr.path[1];
                    if !out.iter().any(|s| s == target) {
                        out.push(target.clone());
                    }
                }
            }
            fn collect_self_scope_fields(t: &ast::TypeRef, out: &mut Vec<String>) {
                match &t.kind {
                    ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
                        for a in args {
                            match a {
                                ast::GenericArg::Scope(sr) => record_sr(sr, out),
                                ast::GenericArg::Type(sub) => collect_self_scope_fields(sub, out),
                                ast::GenericArg::AssociatedBinding(ab) => match &ab.kind {
                                    ast::DynBindingKind::Type { value, .. } => {
                                        collect_self_scope_fields(value, out);
                                    }
                                    ast::DynBindingKind::Constant { ty, .. } => {
                                        collect_self_scope_fields(ty, out);
                                    }
                                    ast::DynBindingKind::Method { .. } => {}
                                },
                                ast::GenericArg::Const(_) => {}
                            }
                        }
                    }
                    ast::TypeKind::ScopePtr { ty, scope } => {
                        if let Some(sr) = scope {
                            record_sr(sr, out);
                        }
                        collect_self_scope_fields(ty, out);
                    }
                    ast::TypeKind::Ref { ty, .. }
                    | ast::TypeKind::RawPtr { ty, .. }
                    | ast::TypeKind::Group(ty)
                    | ast::TypeKind::Optional { ty }
                    | ast::TypeKind::ForScope { ty, .. }
                    | ast::TypeKind::Relaxed(ty) => collect_self_scope_fields(ty, out),
                    ast::TypeKind::Array { element, .. } => collect_self_scope_fields(element, out),
                    ast::TypeKind::Tuple(elems)
                    | ast::TypeKind::Union(elems)
                    | ast::TypeKind::AnonymousBound(elems) => {
                        for e in elems {
                            collect_self_scope_fields(e, out);
                        }
                    }
                    ast::TypeKind::ErrorUnion { ok, err } => {
                        collect_self_scope_fields(ok, out);
                        collect_self_scope_fields(err, out);
                    }
                    ast::TypeKind::Function { params, result, .. }
                    | ast::TypeKind::ForeignFunction { params, result, .. }
                    | ast::TypeKind::Callable { params, result, .. } => {
                        for p in params {
                            collect_self_scope_fields(p, out);
                        }
                        collect_self_scope_fields(result, out);
                    }
                    ast::TypeKind::Wildcard
                    | ast::TypeKind::MetaEval(_)
                    | ast::TypeKind::MetaSplice(_)
                    | ast::TypeKind::MetaBlock(_) => {}
                }
            }
            let mut out: Vec<FieldDecl> = Vec::new();
            for f in fields {
                if out.iter().any(|o| o.name == f.name) {
                    diags.push(diag::error(
                        "E-FIELD-DUPLICATE",
                        f.span,
                        format!("field `{}` is declared more than once", f.name),
                    ));
                }
                let ty = resolve(&f.ty, diags, types);
                out.push(FieldDecl {
                    name: f.name.clone(),
                    ty,
                    default: f.default.clone(),
                    public: owner_kind == AdtKind::Enum || f.public,
                    span: Some(f.span),
                    self_pool_field: None,
                });
            }
            if owner_kind == AdtKind::Record {
                let pool_fields: Vec<(usize, String)> = out
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, decl)| {
                        let norm = types.shallow(decl.ty);
                        matches!(types.data(norm), TyData::Opaque(OpaqueKind::Pool(_)))
                            .then(|| (idx, decl.name.clone()))
                    })
                    .collect();
                for (i, f) in fields.iter().enumerate() {
                    let mut refs = Vec::new();
                    collect_self_scope_fields(&f.ty, &mut refs);
                    if let [target_name] = refs.as_slice()
                        && let Some((pool_idx, _)) = pool_fields
                            .iter()
                            .find(|(pi, n)| *pi != i && n == target_name)
                    {
                        out[i].self_pool_field = Some(*pool_idx as u32);
                    }
                }
            }
            out
        };
    let variants = match item {
        AdtAst::Aggregate(a, _, _) => {
            let mut fields = fields_of(&a.fields, kind, diags, types, &mut resolve);
            if let Some(addr) = scope_addr {
                let arena_ty = types.intern(TyData::Opaque(OpaqueKind::ScopeArena(
                    ScopeAddrSpec::Concrete(addr),
                )));
                fields.push(FieldDecl {
                    name: SCOPE_ARENA_FIELD_NAME.to_string(),
                    ty: arena_ty,
                    default: None,
                    public: false,
                    span: None,
                    self_pool_field: None,
                });
            }
            vec![VariantDecl {
                name: a.name.clone(),
                shape: VariantShape::Record,
                fields,
            }]
        }
        AdtAst::Enum(e, _, _) => {
            let mut vs: Vec<VariantDecl> = Vec::new();
            for v in &e.variants {
                if vs.iter().any(|o| o.name == v.name) {
                    diags.push(diag::error(
                        "E-ENUM-VARIANT-DUPLICATE",
                        v.span,
                        format!("variant `{}` is declared more than once", v.name),
                    ));
                }
                let (shape, fields) = match &v.fields {
                    ast::VariantFields::Unit => (VariantShape::Unit, Vec::new()),
                    ast::VariantFields::Tuple(items) => {
                        let mut fs = Vec::new();
                        for (i, f) in items.iter().enumerate() {
                            let ty = resolve(&f.ty, diags, types);
                            fs.push(FieldDecl {
                                name: i.to_string(),
                                ty,
                                default: None,
                                public: true,
                                span: Some(f.span),
                                self_pool_field: None,
                            });
                        }
                        (VariantShape::Tuple, fs)
                    }
                    ast::VariantFields::Record(fields) => (
                        VariantShape::Record,
                        fields_of(fields, kind, diags, types, &mut resolve),
                    ),
                };
                vs.push(VariantDecl {
                    name: v.name.clone(),
                    shape,
                    fields,
                });
            }
            vs
        }
    };
    let maybe_linear_params: Vec<bool> = generic_info.iter().map(|g| g.maybe_linear).collect();
    AdtDecl {
        module: mid,
        name: qualify(&modules[mid.0 as usize].path, name),
        kind,
        generics: scope,
        generic_bounds: generic_info,
        maybe_linear_params,
        region_params: lifetimes.len() as u32,
        variants,
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr,
        implicit_scope_param,
        min_align,
        must_use,
        span,
    }
}

pub(super) fn collect_adt_methods<'a>(
    mid: ModIdx,
    adt_ref: AdtRef,
    agg: &'a ast::Aggregate,
    items: &mut Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let (host_generics, mut host_lifetimes) = type_generics(
        mid,
        &agg.generics,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        types,
        diags,
    );
    let host_scope_addr = items.adts[adt_ref.0 as usize].scope_addr;
    let host_implicit_scope = items.adts[adt_ref.0 as usize].implicit_scope_param;
    if host_implicit_scope {
        host_lifetimes.push("__implicit_scope".to_string());
    }
    let host_generic_count = host_generics.len();
    let host_args: Vec<Ty> = (0..host_generic_count)
        .map(|i| types.intern(TyData::Param(i as u32)))
        .collect();
    let host_regions: Vec<Option<u32>> =
        (0..host_lifetimes.len()).map(|i| Some(i as u32)).collect();
    let host_scope_addrs: Vec<ScopeAddrSpec> = if host_implicit_scope {
        (0..host_lifetimes.len())
            .map(|i| ScopeAddrSpec::Param(i as u32))
            .collect()
    } else {
        Vec::new()
    };
    let self_ty = types.intern_adt_scoped(adt_ref, host_args, host_regions, host_scope_addrs);
    let adt_name = items.adts[adt_ref.0 as usize].name.clone();
    let host_bare_scope = if let Some(addr) = host_scope_addr {
        Some(BareScopeDefault {
            scope: None,
            addr: ScopeAddrSpec::Concrete(addr),
        })
    } else if host_implicit_scope {
        let r_idx = (host_lifetimes.len() - 1) as u32;
        Some(BareScopeDefault {
            scope: Some(r_idx),
            addr: ScopeAddrSpec::Param(r_idx),
        })
    } else {
        None
    };
    for member in &agg.methods {
        match &member.kind {
            ast::ItemKind::Function(f) => {
                if items.adts[adt_ref.0 as usize]
                    .methods
                    .iter()
                    .any(|m| m.name == f.name)
                {
                    diags.push(diag::error(
                        diag::NAME_DUPLICATE,
                        member.span,
                        format!(
                            "method `{}` is declared more than once on `{adt_name}`",
                            f.name
                        ),
                    ));
                    continue;
                }
                let host_scope: Vec<String> =
                    host_generics.iter().map(|g| g.name.clone()).collect();
                let (method_generics, method_lifetimes) = type_generics_in_scope(
                    mid,
                    &f.generics,
                    &host_scope,
                    &host_lifetimes,
                    &items.modules,
                    &items.mod_by_path,
                    &items.adt_kinds,
                    types,
                    diags,
                );
                let mut combined_generics = host_generics.clone();
                combined_generics.extend(method_generics);
                let mut combined_lifetimes = host_lifetimes.clone();
                combined_lifetimes.extend(method_lifetimes);
                let mut bare_scope = host_bare_scope;
                let mut implicit_result_scope: Option<u32> = None;
                if bare_scope.is_none()
                    && fn_sig_needs_implicit_scope(
                        f,
                        mid,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_implicit_scope,
                    )
                {
                    let r_idx = combined_lifetimes.len() as u32;
                    combined_lifetimes.push("__result_scope".to_string());
                    bare_scope = Some(BareScopeDefault {
                        scope: Some(r_idx),
                        addr: ScopeAddrSpec::Param(r_idx),
                    });
                    implicit_result_scope = Some(r_idx);
                }
                let explicit_generic_count = combined_generics.len();
                let mut combined_scope: Vec<String> =
                    combined_generics.iter().map(|g| g.name.clone()).collect();
                if !f.where_clause.is_empty() {
                    let _ = apply_where_clause(
                        &f.where_clause,
                        &mut combined_generics,
                        &combined_scope,
                        &combined_lifetimes,
                        mid,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        types,
                        diags,
                    );
                }
                let anon_map = desugar_param_anonymous_bounds(
                    &f.params,
                    &mut combined_generics,
                    &mut combined_scope,
                    &combined_lifetimes,
                    mid,
                    &items.modules,
                    &items.mod_by_path,
                    &items.adt_kinds,
                    Some(self_ty),
                    types,
                    diags,
                );
                let fn_ref = FnRef(items.fns.len() as u32);
                let mut params = Vec::with_capacity(f.params.len());
                for p in &f.params {
                    let ty = resolve_type_full_ext(
                        &p.ty,
                        mid,
                        &combined_scope,
                        &combined_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        &items.adt_implicit_scope,
                        Some(self_ty),
                        None,
                        bare_scope,
                        &[],
                        &anon_map,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    params.push(ParamInfo {
                        mutable: p.mutable,
                        name: p.name.clone(),
                        ty,
                        span: p.span,
                    });
                }
                let mut opaque_return_bounds = None;
                let result = match &f.return_type {
                    Some(t) => resolve_type_full_ext(
                        t,
                        mid,
                        &combined_scope,
                        &combined_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        &items.adt_implicit_scope,
                        Some(self_ty),
                        Some(fn_ref),
                        bare_scope,
                        &[],
                        &HashMap::new(),
                        Some(&mut opaque_return_bounds),
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    }),
                    None => types.unit(),
                };
                let has_self = f.params.first().is_some_and(|p| p.name == "self");
                let mut state_contracts = Vec::new();
                resolve_with_contract(
                    f.with_contract.as_ref(),
                    member.public,
                    mid,
                    &items.modules,
                    &items.mod_by_path,
                    &params,
                    &combined_lifetimes,
                    &items.adts,
                    types,
                    &mut state_contracts,
                    diags,
                );
                let result_scope_param = detect_result_scope_param(
                    &params,
                    &combined_generics,
                    result,
                    implicit_result_scope,
                    types,
                );
                let requires_trust = contract_has_trust(f.with_contract.as_ref());
                let sync_only = contract_has_sync(f.with_contract.as_ref());
                items.fns.push(FnDecl {
                    module: mid,
                    name: format!("{adt_name}::{}", f.name),
                    generics: combined_generics,
                    explicit_generic_count,
                    region_params: combined_lifetimes,
                    params,
                    result,
                    opaque_return_bounds,
                    self_ty: Some(self_ty),
                    role: FnRoleSpec::Normal,
                    resume_mode: zil_ir::body::ResumeMode::Local,
                    state_contracts,
                    requires_trust,
                    sync_only,
                    result_scope_param,
                    placing_scope_params: Vec::new(),
                    task_scope_params: Vec::new(),
                    must_use: parse_must_use_attr(&member.attributes, diags),
                    ast: f,
                });
                items.adts[adt_ref.0 as usize]
                    .methods
                    .push(InlineMethodDecl {
                        name: f.name.clone(),
                        fn_ref,
                        public: member.public,
                        has_self,
                        host_generic_count,
                    });
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::TypeAlias(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Meta(_) => {
                diags.push(diag::unsupported(
                    "non-function aggregate member",
                    member.span,
                ));
            }
        }
    }
}

/// Whether `ty` implements the built-in `StableAddr` contract (`zil_scope.md §6.1`):
/// moving the owner does not move the borrowed heap/indirect payload, and
/// shared borrows observe a stable address.
pub(crate) fn is_stable_addr(ty: Ty, types: &Types, adts: &[AdtDecl]) -> bool {
    match types.data(ty) {
        TyData::Opaque(
            OpaqueKind::ScopeArena(_)
            | OpaqueKind::Pool(_)
            | OpaqueKind::Vec(_)
            | OpaqueKind::VecIntoIter(_),
        ) => true,
        TyData::BoxDyn { .. } => true,
        TyData::Adt { adt, .. } => {
            if let Some(decl) = adts.get(adt.0 as usize) {
                if decl.scope_addr.is_some() {
                    return true;
                }
                let name = decl.name.as_str();
                name == "String"
                    || name.ends_with(".String")
                    || name == "Vec"
                    || name.ends_with(".Vec")
                    || name == "Box"
                    || name.ends_with(".Box")
            } else {
                false
            }
        }
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Tuple(_)
        | TyData::Array { .. }
        | TyData::Slice(_)
        | TyData::Ref { .. }
        | TyData::ScopePtr { .. }
        | TyData::RawPtr { .. }
        | TyData::ErrorUnion { .. }
        | TyData::Union { .. }
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ArrayConst { .. }
        | TyData::Opaque(_)
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

pub(super) fn collect_ref_sources_in_type<'a>(t: &'a ast::TypeRef, out: &mut Vec<(&'a str, Span)>) {
    pub(super) fn collect_source<'a>(
        src: &'a ast::SourceRef,
        span: Span,
        out: &mut Vec<(&'a str, Span)>,
    ) {
        match src {
            ast::SourceRef::Path(path) => {
                if let Some(first) = path.first() {
                    out.push((first.as_str(), span));
                }
            }
            ast::SourceRef::Set(items) => {
                for item in items {
                    collect_source(item, span, out);
                }
            }
        }
    }
    match &t.kind {
        ast::TypeKind::Ref { ty, source, .. } => {
            if let Some(src) = source {
                collect_source(src, t.span, out);
            }
            collect_ref_sources_in_type(ty, out);
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for arg in args {
                if let ast::GenericArg::Type(ty) = arg {
                    collect_ref_sources_in_type(ty, out);
                }
            }
        }
        ast::TypeKind::ScopePtr { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Group(ty)
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::ForScope { ty, .. }
        | ast::TypeKind::Array { element: ty, .. } => collect_ref_sources_in_type(ty, out),
        ast::TypeKind::Tuple(tys)
        | ast::TypeKind::Union(tys)
        | ast::TypeKind::AnonymousBound(tys) => {
            for ty in tys {
                collect_ref_sources_in_type(ty, out);
            }
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_ref_sources_in_type(ok, out);
            collect_ref_sources_in_type(err, out);
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            for p in params {
                collect_ref_sources_in_type(p, out);
            }
            collect_ref_sources_in_type(result, out);
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

/// Validates sibling-field borrow sources (`struct S { buf: ..., v: u8^buf }`,
/// `zil_scope.md §6.1, §12 L550`): any sibling field referenced as a borrow
/// source must implement `StableAddr` and cannot be the same field.
pub(super) fn validate_sibling_field_borrows(
    agg_asts: &[(AdtRef, &ast::Aggregate)],
    adts: &[AdtDecl],
    types: &Types,
    diags: &mut Vec<Diagnostic>,
) {
    for &(adt_ref, agg) in agg_asts {
        let Some(decl) = adts.get(adt_ref.0 as usize) else {
            continue;
        };
        let Some(variant) = decl.variants.first() else {
            continue;
        };
        let scope_params: HashSet<&str> = agg
            .generics
            .iter()
            .filter(|g| matches!(g.kind, ast::GenericParamKind::Scope))
            .map(|g| g.name.as_str())
            .collect();
        for (fi, ast_field) in agg.fields.iter().enumerate() {
            let mut sources = Vec::new();
            collect_ref_sources_in_type(&ast_field.ty, &mut sources);
            for (src_name, span) in sources {
                if scope_params.contains(src_name) {
                    continue;
                }
                let Some(src_idx) = variant.fields.iter().position(|f| f.name == src_name) else {
                    continue;
                };
                if src_idx == fi {
                    diags.push(diag::error(
                        "E-SELF-BORROW-FIELD",
                        span,
                        format!("field `{src_name}` cannot borrow from itself"),
                    ));
                } else if !is_stable_addr(variant.fields[src_idx].ty, types, adts) {
                    diags.push(diag::error(
                        "E-STABLE-ADDR-REQUIRED",
                        span,
                        format!(
                            "sibling field borrow source `{src_name}` must implement `StableAddr` (inline storage moves with the enclosing struct)"
                        ),
                    ));
                }
            }
        }
    }
}

/// Canonicalizes a `with @p...` scope access mode into a unified [`zil_ir::body::ScopeAccessContract`]
/// shared across ordinary functions, trait methods, `dyn` dispatch, and cross-package effective signatures.
pub(crate) fn lower_scope_access_contract(
    scope_region: u32,
    mode: &ast::AccessMode,
    resolve_adt: &impl Fn(&[String]) -> Option<String>,
) -> zil_ir::body::ScopeAccessContract {
    let canonicalize_path = |path: &[String]| -> Vec<String> {
        if path.len() >= 2 {
            for k in (1..path.len()).rev() {
                if let Some(canon_adt) = resolve_adt(&path[..k]) {
                    let mut out = Vec::with_capacity(1 + (path.len() - k));
                    out.push(canon_adt);
                    out.extend(path[k..].iter().cloned());
                    return out;
                }
            }
        }
        path.to_vec()
    };
    match mode {
        ast::AccessMode::Read => zil_ir::body::ScopeAccessContract::read_only(scope_region),
        ast::AccessMode::Write => zil_ir::body::ScopeAccessContract::full_write(scope_region),
        ast::AccessMode::Fields(fas) => {
            let write_all = fas.iter().any(|fa| {
                matches!(
                    fa,
                    ast::FieldAccess::Field {
                        wildcard: true,
                        unique: true,
                        ..
                    }
                )
            });
            let read_all = write_all
                || fas.iter().any(|fa| {
                    matches!(
                        fa,
                        ast::FieldAccess::Field {
                            wildcard: true,
                            unique: false,
                            ..
                        }
                    )
                });
            let place = fas
                .iter()
                .any(|fa| matches!(fa, ast::FieldAccess::Place(_)));
            let mut write_fields: Vec<Vec<String>> = if write_all {
                Vec::new()
            } else {
                fas.iter()
                    .filter_map(|fa| match fa {
                        ast::FieldAccess::Field {
                            path,
                            wildcard: false,
                            unique: true,
                            ..
                        } if !path.is_empty() => Some(canonicalize_path(path)),
                        ast::FieldAccess::Place(_) | ast::FieldAccess::Field { .. } => None,
                    })
                    .collect()
            };
            write_fields.sort();
            write_fields.dedup();
            let mut read_fields: Vec<Vec<String>> = if read_all {
                Vec::new()
            } else {
                fas.iter()
                    .filter_map(|fa| match fa {
                        ast::FieldAccess::Field {
                            path,
                            wildcard: false,
                            unique: false,
                            ..
                        } if !path.is_empty() => Some(canonicalize_path(path)),
                        ast::FieldAccess::Place(_) | ast::FieldAccess::Field { .. } => None,
                    })
                    .filter(|p| !write_fields.contains(p))
                    .collect()
            };
            read_fields.sort();
            read_fields.dedup();
            zil_ir::body::ScopeAccessContract {
                scope_region,
                read_all,
                write_all,
                place,
                read_fields,
                write_fields,
            }
        }
    }
}

/// Resolves ZIL 2.0 `with ...` contracts (`spec/scope.md §7.3–§7.4`)
/// into IR `StateContractClause` entries verified independently by `zil-solve` and `zil-check`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_with_contract(
    with_contract: Option<&ast::Contract>,
    is_pub: bool,
    mid: ModIdx,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    params: &[ParamInfo],
    region_params: &[String],
    adts: &[AdtDecl],
    types: &Types,
    state_contracts: &mut Vec<zil_ir::body::StateContractClause>,
    diags: &mut Vec<Diagnostic>,
) {
    use zil_ir::body::{FieldIdx, StateContractClause};

    let recv_info: Option<(bool, AdtRef)> =
        params.first().filter(|p| p.name == "self").and_then(|p| {
            if let TyData::Ref {
                mutable, pointee, ..
            } = types.data(p.ty)
                && let TyData::Adt { adt, .. } = types.data(*pointee)
                && matches!(
                    adts.get(adt.0 as usize).map(|d| d.kind),
                    Some(AdtKind::Record)
                )
            {
                Some((*mutable, *adt))
            } else {
                None
            }
        });

    let resolve_adt = |prefix: &[String]| -> Option<String> {
        match lookup_item_in(modules, mod_by_path, mid, prefix) {
            Some(ItemRef::Adt(r)) => adts.get(r.0 as usize).map(|a| a.name.clone()),
            Some(ItemRef::TypeAlias(tm, ti)) => {
                let (_, target) = modules[tm.0 as usize].type_aliases[ti as usize];
                if let TyData::Adt { adt, .. } = types.data(target) {
                    adts.get(adt.0 as usize).map(|a| a.name.clone())
                } else {
                    None
                }
            }
            Some(ItemRef::Fn(_) | ItemRef::Foreign(_) | ItemRef::Trait(_) | ItemRef::Const(_))
            | None => None,
        }
    };

    let mut saw_self_contract = false;
    if let Some(contract) = with_contract {
        for item in &contract.items {
            match item {
                ast::ContractItem::Sync(_) => {
                    if !state_contracts.contains(&StateContractClause::SyncOnly) {
                        state_contracts.push(StateContractClause::SyncOnly);
                    }
                }
                ast::ContractItem::Trust(_) => {}
                ast::ContractItem::Access(access) => match &access.scope {
                    ast::AccessTarget::SelfReceiver => {
                        saw_self_contract = true;
                        let Some((recv_mut, recv_adt)) = recv_info else {
                            diags.push(diag::error(
                                "E-WITH-CONTRACT",
                                access.span,
                                "`with self...` requires a `self: Self^` or `self: Self~` struct receiver",
                            ));
                            continue;
                        };
                        let fields = &adts[recv_adt.0 as usize].variants[0].fields;
                        match &access.mode {
                            ast::AccessMode::Read => {
                                if !state_contracts
                                    .contains(&StateContractClause::ReceiverFieldsBounded)
                                {
                                    state_contracts
                                        .push(StateContractClause::ReceiverFieldsBounded);
                                }
                                for fi in 0..fields.len() {
                                    state_contracts.push(
                                        StateContractClause::ReceiverFieldAccess {
                                            field: FieldIdx(fi as u32),
                                            write: false,
                                        },
                                    );
                                }
                            }
                            ast::AccessMode::Write => {
                                if !recv_mut {
                                    diags.push(diag::error(
                                        "E-WITH-CONTRACT",
                                        access.span,
                                        "`with self~` requires an exclusive receiver `self: Self~`",
                                    ));
                                }
                            }
                            ast::AccessMode::Fields(field_accesses) => {
                                if !state_contracts
                                    .contains(&StateContractClause::ReceiverFieldsBounded)
                                {
                                    state_contracts
                                        .push(StateContractClause::ReceiverFieldsBounded);
                                }
                                for fa in field_accesses {
                                    match fa {
                                        ast::FieldAccess::Place(sp) => {
                                            diags.push(diag::error(
                                                "E-WITH-CONTRACT",
                                                *sp,
                                                "placement `@` is only valid in scope contracts `with @p{...}`, not `with self{...}`",
                                            ));
                                        }
                                        ast::FieldAccess::Field {
                                            path,
                                            wildcard,
                                            unique,
                                            span,
                                        } => {
                                            if *unique && !recv_mut {
                                                diags.push(diag::error(
                                                    "E-WITH-CONTRACT",
                                                    *span,
                                                    "exclusive field access `~` in `with self{...}` requires `self: Self~`",
                                                ));
                                                continue;
                                            }
                                            if *wildcard {
                                                for (fi, f) in fields.iter().enumerate() {
                                                    if !f.public {
                                                        state_contracts.push(
                                                            StateContractClause::ReceiverFieldAccess {
                                                                field: FieldIdx(fi as u32),
                                                                write: *unique,
                                                            },
                                                        );
                                                    }
                                                }
                                            } else if let Some(fname) = path.first() {
                                                let Some(fi) =
                                                    fields.iter().position(|f| f.name == *fname)
                                                else {
                                                    diags.push(diag::error(
                                                        "E-WITH-CONTRACT",
                                                        *span,
                                                        format!(
                                                            "unknown field `{fname}` on receiver `{}`",
                                                            adts[recv_adt.0 as usize].name
                                                        ),
                                                    ));
                                                    continue;
                                                };
                                                if is_pub && !fields[fi].public {
                                                    diags.push(diag::error(
                                                        "E-WITH-PRIVATE-FIELD",
                                                        *span,
                                                        format!(
                                                            "public function `with self{{...}}` cannot name private field `{fname}`; summarize non-public fields with `_`"
                                                        ),
                                                    ));
                                                    continue;
                                                }
                                                state_contracts.push(
                                                    StateContractClause::ReceiverFieldAccess {
                                                        field: FieldIdx(fi as u32),
                                                        write: *unique,
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ast::AccessTarget::Scope(scope_ref) => {
                        if let Some(sname) = scope_ref.as_single_name()
                            && let Some(ridx) = region_params.iter().rposition(|r| r == sname)
                        {
                            let sc = lower_scope_access_contract(
                                ridx as u32,
                                &access.mode,
                                &resolve_adt,
                            );
                            state_contracts.push(StateContractClause::ScopeAccess(Box::new(sc)));
                        }
                    }
                },
            }
        }
    }
    if is_pub && !saw_self_contract && recv_info.is_some() {
        state_contracts.push(StateContractClause::ExportedReceiverWhole);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_fn<'a>(
    mid: ModIdx,
    fn_ref: FnRef,
    attrs: &[ast::Attribute],
    f: &'a ast::Function,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adt_implicit_scope: &[bool],
    adts: &[AdtDecl],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> FnDecl<'a> {
    let (mut generics, mut region_params) = type_generics(
        mid,
        &f.generics,
        modules,
        mod_by_path,
        adt_kinds,
        types,
        diags,
    );
    let mut bare_scope = None;
    let mut implicit_result_scope = None;
    if fn_sig_needs_implicit_scope(f, mid, modules, mod_by_path, adt_implicit_scope) {
        let r_idx = region_params.len() as u32;
        region_params.push("__result_scope".to_string());
        bare_scope = Some(BareScopeDefault {
            scope: Some(r_idx),
            addr: ScopeAddrSpec::Param(r_idx),
        });
        implicit_result_scope = Some(r_idx);
    }
    let explicit_generic_count = generics.len();
    let mut scope: Vec<String> = generics.iter().map(|g| g.name.clone()).collect();
    if !f.where_clause.is_empty() {
        let _ = apply_where_clause(
            &f.where_clause,
            &mut generics,
            &scope,
            &region_params,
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
        &mut generics,
        &mut scope,
        &region_params,
        mid,
        modules,
        mod_by_path,
        adt_kinds,
        None,
        types,
        diags,
    );
    let mut params = Vec::new();
    for p in &f.params {
        let raw_ty = resolve_type_full_ext(
            &p.ty,
            mid,
            &scope,
            &region_params,
            modules,
            mod_by_path,
            adt_kinds,
            adt_implicit_scope,
            None,
            None,
            bare_scope,
            &[],
            &anon_map,
            None,
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        });
        let ty = raw_ty;
        params.push(ParamInfo {
            mutable: p.mutable,
            name: p.name.clone(),
            ty,
            span: p.span,
        });
    }
    let resume_mode = zil_ir::body::ResumeMode::Local;
    let mut state_contracts = Vec::new();
    let is_pub = modules[mid.0 as usize].publics.contains(&f.name);
    resolve_with_contract(
        f.with_contract.as_ref(),
        is_pub,
        mid,
        modules,
        mod_by_path,
        &params,
        &region_params,
        adts,
        types,
        &mut state_contracts,
        diags,
    );
    let mut opaque_return_bounds = None;
    let raw_result = match &f.return_type {
        Some(t) => resolve_type_full_ext(
            t,
            mid,
            &scope,
            &region_params,
            modules,
            mod_by_path,
            adt_kinds,
            adt_implicit_scope,
            None,
            Some(fn_ref),
            bare_scope,
            &[],
            &HashMap::new(),
            Some(&mut opaque_return_bounds),
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        }),
        None => types.unit(),
    };
    let result = raw_result;
    let result_scope_param =
        detect_result_scope_param(&params, &generics, result, implicit_result_scope, types);
    let requires_trust = contract_has_trust(f.with_contract.as_ref());
    let sync_only = contract_has_sync(f.with_contract.as_ref());
    FnDecl {
        module: mid,
        name: qualify(&modules[mid.0 as usize].path, &f.name),
        generics,
        explicit_generic_count,
        region_params,
        params,
        result,
        opaque_return_bounds,
        self_ty: None,
        role: FnRoleSpec::Normal,
        resume_mode,
        state_contracts,
        requires_trust,
        sync_only,
        result_scope_param,
        placing_scope_params: Vec::new(),
        task_scope_params: Vec::new(),
        must_use: parse_must_use_attr(attrs, diags),
        ast: f,
    }
}

pub(super) fn contract_has_trust(with_contract: Option<&ast::Contract>) -> bool {
    with_contract.is_some_and(|c| {
        c.items
            .iter()
            .any(|it| matches!(it, ast::ContractItem::Trust(_)))
    })
}

pub(super) fn contract_has_sync(with_contract: Option<&ast::Contract>) -> bool {
    with_contract.is_some_and(|c| {
        c.items
            .iter()
            .any(|it| matches!(it, ast::ContractItem::Sync(_)))
    })
}

pub(crate) fn is_c_abi_param(ty: Ty, types: &Types) -> bool {
    if matches!(
        types.data(ty),
        TyData::Int(_)
            | TyData::Float(_)
            | TyData::RawPtr { .. }
            | TyData::Opaque(OpaqueKind::ForeignHandle | OpaqueKind::ForeignCallback { .. })
            | TyData::Error
    ) {
        return true;
    }
    if let TyData::Adt {
        adt: AdtRef(0),
        args,
        ..
    } = types.data(ty)
        && args.len() == 1
    {
        return matches!(types.data(types.shallow(args[0])), TyData::RawPtr { .. });
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_foreign(
    mid: ModIdx,
    abi: &str,
    trusted: bool,
    attrs: &[ast::Attribute],
    f: &ast::Function,
    span: Span,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    _adts: &[AdtDecl],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> ForeignDeclInfo {
    if abi.trim_matches('"') != "C" {
        diags.push(diag::error(
            diag::FFI_DECLARATION,
            span,
            format!("unsupported extern ABI `{abi}`; only \"C\" is supported"),
        ));
    }
    if !f.generics.is_empty() || !f.where_clause.is_empty() {
        diags.push(diag::error(
            diag::FFI_DECLARATION,
            span,
            "extern \"C\" functions cannot be generic",
        ));
    }
    if !matches!(f.body, ast::FunctionBody::Declaration) {
        diags.push(diag::error(
            diag::FFI_DECLARATION,
            span,
            "extern \"C\" functions cannot have a body",
        ));
    }
    let mut params = Vec::new();
    for p in &f.params {
        let ty = resolve_type_in(
            &p.ty,
            mid,
            &[],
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
        let ok = is_c_abi_param(ty, types);
        if !ok {
            diags.push(diag::error(
                diag::FFI_DECLARATION,
                p.span,
                "extern \"C\" parameter type is outside the C value ABI",
            ));
        }
        params.push(ty);
    }
    let result = match &f.return_type {
        Some(t) => resolve_type_in(
            t,
            mid,
            &[],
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
        }),
        None => types.unit(),
    };
    if !matches!(types.data(result), TyData::Unit) && !is_c_abi_param(result, types) {
        diags.push(diag::error(
            diag::FFI_DECLARATION,
            span,
            "extern \"C\" return type is outside the C value ABI",
        ));
    }
    let requires_trust = contract_has_trust(f.with_contract.as_ref());
    ForeignDeclInfo {
        name: f.name.clone(),
        symbol: f.name.clone(),
        params,
        noescape_params: Vec::new(),
        callback_role: None,
        thread_async_driver_transfer: false,
        result,
        trusted,
        requires_trust,
        must_use: parse_must_use_attr(attrs, diags),
        span,
    }
}
