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
                .filter(|&n| n > 0 && n.is_power_of_two());
            if let Some(n) = valid {
                out = Some(out.map_or(n, |prev: u32| prev.max(n)));
            } else {
                diags.push(diag::error(
                    "E-ATTR-ALIGN",
                    attr.span,
                    "`#[align(N)]` requires a positive power-of-two byte alignment",
                ));
            }
        }
    }
    out
}

pub(super) fn promote_to_managed(ty: Ty, types: &mut Types) -> Option<Ty> {
    match types.data(ty).clone() {
        TyData::Desc(inner) | TyData::Managed(inner) => Some(types.intern(TyData::Managed(inner))),
        TyData::Error => Some(ty),
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::ArrayConst { .. }
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Adt { .. }
        | TyData::Tuple(_)
        | TyData::Union(_)
        | TyData::Array { .. }
        | TyData::Slice(_)
        | TyData::Ref { .. }
        | TyData::ScopePtr { .. }
        | TyData::RawPtr { .. }
        | TyData::Opaque(_)
        | TyData::ErrorUnion { .. }
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::Dyn { .. }
        | TyData::OwnedDyn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::Var(_) => None,
    }
}

pub(super) fn promote_carrier_or_error_ok(ty: Ty, types: &mut Types) -> Option<Ty> {
    if let Some(m) = promote_to_managed(ty, types) {
        return Some(m);
    }
    if let TyData::ErrorUnion { ok, err } = types.data(ty).clone()
        && let Some(m) = promote_to_managed(ok, types)
    {
        return Some(types.intern(TyData::ErrorUnion { ok: m, err }));
    }
    if let TyData::Union(members) = types.data(ty).clone() {
        let mut changed = false;
        let mut next = Vec::with_capacity(members.len());
        for m in members {
            if let Some(pm) = promote_to_managed(m, types) {
                if pm != m {
                    changed = true;
                }
                next.push(pm);
            } else {
                next.push(m);
            }
        }
        if changed {
            return Some(types.canonicalize_union_raw(next));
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
                ast::AggregateKind::Package => AdtKind::Package,
                ast::AggregateKind::Resource => AdtKind::Resource,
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
            let mut out: Vec<FieldDecl> = Vec::new();
            for f in fields {
                if out.iter().any(|o| o.name == f.name) {
                    diags.push(diag::error(
                        "E-FIELD-DUPLICATE",
                        f.span,
                        format!("field `{}` is declared more than once", f.name),
                    ));
                }
                let raw_ty = resolve(&f.ty, diags, types);
                let ty = if f.manages {
                    if owner_kind != AdtKind::Package {
                        diags.push(diag::error(
                            diag::RESOURCE_TYPE,
                            f.span,
                            "`manages` fields are only allowed in a `package`",
                        ));
                        types.error()
                    } else if let Some(managed) = promote_to_managed(raw_ty, types) {
                        managed
                    } else {
                        diags.push(diag::error(
                            diag::RESOURCE_TYPE,
                            f.span,
                            "`manages` field must have a resource, `Store<T>` or `ByteBuffer` type",
                        ));
                        types.error()
                    }
                } else {
                    if let TyData::Desc(inner) = types.data(raw_ty)
                        && matches!(
                            types.data(*inner),
                            TyData::Opaque(OpaqueKind::ByteBuffer | OpaqueKind::OwnedStore(_))
                        )
                    {
                        diags.push(diag::error(
                            diag::RESOURCE_TYPE,
                            f.span,
                            "Store and ByteBuffer fields require `manages`",
                        ));
                    }
                    raw_ty
                };
                out.push(FieldDecl {
                    name: f.name.clone(),
                    ty,
                    default: f.default.clone(),
                    public: owner_kind == AdtKind::Enum || f.public,
                });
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
                            let raw_ty = resolve(&f.ty, diags, types);
                            let ty = if f.manages {
                                if let Some(managed) = promote_to_managed(raw_ty, types) {
                                    managed
                                } else {
                                    diags.push(diag::error(
                                        diag::RESOURCE_TYPE,
                                        f.span,
                                        "`manages` field must have a resource, `Store<T>` or `ByteBuffer` type",
                                    ));
                                    types.error()
                                }
                            } else {
                                raw_ty
                            };
                            fs.push(FieldDecl {
                                name: i.to_string(),
                                ty,
                                default: None,
                                public: true,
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
    let _ = span;
    AdtDecl {
        module: mid,
        name: qualify(&modules[mid.0 as usize].path, name),
        kind,
        generics: scope,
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
                if !f.contract.is_empty() {
                    let has_non_result = f.contract.iter().any(|c| c.name != "result");
                    if has_non_result {
                        diags.push(diag::unsupported("function contracts", f.span));
                    }
                }
                let (method_generics, method_lifetimes) = type_generics(
                    mid,
                    &f.generics,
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
                let combined_scope: Vec<String> =
                    combined_generics.iter().map(|g| g.name.clone()).collect();
                let fn_ref = FnRef(items.fns.len() as u32);
                let mut params = Vec::with_capacity(f.params.len());
                for p in &f.params {
                    let ty = resolve_type_full(
                        &p.ty,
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
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    params.push(ParamInfo {
                        name: p.name.clone(),
                        ty,
                        span: p.span,
                    });
                }
                let result = match &f.return_type {
                    Some(t) => resolve_type_full(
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
                    &params,
                    &combined_lifetimes,
                    &items.adts,
                    types,
                    &mut state_contracts,
                    diags,
                );
                let result_scope_param =
                    detect_result_scope_param(&params, result, implicit_result_scope, types);
                items.fns.push(FnDecl {
                    module: mid,
                    name: format!("{adt_name}::{}", f.name),
                    generics: combined_generics,
                    region_params: combined_lifetimes,
                    params,
                    result,
                    self_ty: Some(self_ty),
                    role: FnRoleSpec::Normal,
                    resume_mode: zil_ir::body::ResumeMode::Local,
                    state_contracts,
                    result_scope_param,
                    placing_scope_params: Vec::new(),
                    task_scope_params: Vec::new(),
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

pub(super) enum ProtocolStateDomain<'a> {
    /// Built-in 3-state handles (`Task`, `Registration`, `AsyncRegistration`).
    Builtin,
    /// User-defined finite state protocol: either an `enum` directly or a
    /// `struct`/`package`/`resource` with an `enum`-typed `state` field.
    UserEnum {
        enum_short: &'a str,
        variants: &'a [VariantDecl],
    },
}

pub(super) fn protocol_state_domain<'a>(
    ty: Ty,
    adts: &'a [AdtDecl],
    types: &Types,
) -> Option<ProtocolStateDomain<'a>> {
    let mut inner = ty;
    while let TyData::Ref { pointee, .. } | TyData::Managed(pointee) | TyData::Desc(pointee) =
        types.data(inner)
    {
        inner = *pointee;
    }
    match types.data(inner) {
        TyData::Opaque(
            OpaqueKind::Task { .. }
            | OpaqueKind::Registration(_)
            | OpaqueKind::AsyncRegistration(_),
        )
        | TyData::Param(_)
        | TyData::Error => Some(ProtocolStateDomain::Builtin),
        TyData::Adt { adt, .. } => {
            let decl = adts.get(adt.0 as usize)?;
            if decl.kind == AdtKind::Enum && !decl.variants.is_empty() && decl.variants.len() <= 64
            {
                let short = decl.name.rsplit('.').next().unwrap_or(&decl.name);
                return Some(ProtocolStateDomain::UserEnum {
                    enum_short: short,
                    variants: &decl.variants,
                });
            }
            if decl.variants.len() == 1
                && let Some(state_field) =
                    decl.variants[0].fields.iter().find(|f| f.name == "state")
                && let TyData::Adt { adt: state_adt, .. } = types.data(state_field.ty)
                && let Some(state_decl) = adts.get(state_adt.0 as usize)
                && state_decl.kind == AdtKind::Enum
                && !state_decl.variants.is_empty()
                && state_decl.variants.len() <= 64
            {
                let short = state_decl
                    .name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&state_decl.name);
                return Some(ProtocolStateDomain::UserEnum {
                    enum_short: short,
                    variants: &state_decl.variants,
                });
            }
            None
        }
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
        | TyData::RawPtr { .. }
        | TyData::ScopePtr { .. }
        | TyData::Managed(_)
        | TyData::Desc(_)
        | TyData::ErrorUnion { .. }
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::Dyn { .. }
        | TyData::OwnedDyn { .. }
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Opaque(_)
        | TyData::Var(_) => None,
    }
}

pub(super) fn parse_state_term(
    term: &ast::ContractTerm,
    params: &[ParamInfo],
    adts: &[AdtDecl],
    types: &Types,
    diags: &mut Vec<Diagnostic>,
) -> Option<Option<(u32, zil_ir::body::ProtocolStateSet)>> {
    if term.path.as_slice() != ["state"] || term.arguments.len() < 2 {
        return None;
    }
    let [pname] = term.arguments[0].path.as_slice() else {
        return None;
    };
    let Some(param_idx) = params.iter().position(|p| p.name == *pname) else {
        diags.push(diag::error(
            diag::RESOURCE_RESULT_MODE,
            term.arguments[0].span,
            format!(
                "contract `state(...)` must name a parameter of this function, found `{pname}`"
            ),
        ));
        return Some(None);
    };
    if !term.arguments[0].arguments.is_empty() {
        diags.push(diag::error(
            diag::RESOURCE_RESULT_MODE,
            term.arguments[0].span,
            format!(
                "contract `state(...)` must name a parameter of this function, found `{pname}`"
            ),
        ));
        return Some(None);
    }
    let Some(domain) = protocol_state_domain(params[param_idx].ty, adts, types) else {
        diags.push(diag::error(
            diag::RESOURCE_RESULT_MODE,
            params[param_idx].span,
            format!(
                "protocol state contract parameter `{pname}` must be a built-in protocol handle or a user struct/package/resource with an enum `state` field"
            ),
        ));
        return Some(None);
    };
    let mut mask: u64 = 0;
    let mut ok = true;
    for st in &term.arguments[1..] {
        let bit = match &domain {
            ProtocolStateDomain::Builtin => match st.path.as_slice() {
                [s] if st.arguments.is_empty() && s == "Open" => {
                    Some(zil_ir::body::ProtocolStateSet::OPEN)
                }
                [s] if st.arguments.is_empty() && s == "Closing" => {
                    Some(zil_ir::body::ProtocolStateSet::CLOSING)
                }
                [s] if st.arguments.is_empty() && s == "Closed" => {
                    Some(zil_ir::body::ProtocolStateSet::CLOSED)
                }
                _ => None,
            },
            ProtocolStateDomain::UserEnum {
                enum_short,
                variants,
            } => {
                if !st.arguments.is_empty() {
                    None
                } else {
                    let vname = match st.path.as_slice() {
                        [v] => Some(v.as_str()),
                        [en, v] if en == enum_short => Some(v.as_str()),
                        _ => None,
                    };
                    vname.and_then(|vn| {
                        variants
                            .iter()
                            .position(|v| v.name == vn)
                            .map(|idx| 1u64 << idx)
                    })
                }
            }
        };
        if let Some(b) = bit {
            mask |= b;
        } else {
            ok = false;
            match &domain {
                ProtocolStateDomain::Builtin => {
                    diags.push(diag::error(
                        diag::RESOURCE_RESULT_MODE,
                        st.span,
                        "contract `state(...)` only accepts `Open`, `Closing`, or `Closed`",
                    ));
                }
                ProtocolStateDomain::UserEnum { enum_short, .. } => {
                    diags.push(diag::error(
                        diag::RESOURCE_RESULT_MODE,
                        st.span,
                        format!(
                            "contract `state(...)` expects a variant of protocol state enum `{enum_short}`"
                        ),
                    ));
                }
            }
        }
    }
    if ok && mask != 0 {
        Some(Some((
            param_idx as u32,
            zil_ir::body::ProtocolStateSet(mask),
        )))
    } else {
        Some(None)
    }
}

pub(super) fn parse_fn_contracts(
    clauses: &[ast::ContractClause],
    params: &[ParamInfo],
    adts: &[AdtDecl],
    types: &Types,
    diags: &mut Vec<Diagnostic>,
) -> (
    ResultMode,
    zil_ir::body::ResumeMode,
    Vec<zil_ir::body::StateContractClause>,
) {
    let mut result_mode = ResultMode::Default;
    let mut resume_mode: Option<zil_ir::body::ResumeMode> = None;
    let mut state_contracts: Vec<zil_ir::body::StateContractClause> = Vec::new();
    for c in clauses {
        if c.name == "result" {
            for term in &c.terms {
                let next = match term.path.as_slice() {
                    [s] if s == "create" && term.arguments.is_empty() => Some(ResultMode::Create),
                    [s] if s == "give" && term.arguments.is_empty() => Some(ResultMode::Give),
                    _ => None,
                };
                match next {
                    Some(m) if result_mode == ResultMode::Default || result_mode == m => {
                        result_mode = m
                    }
                    Some(_) => diags.push(diag::error(
                        diag::RESOURCE_RESULT_MODE,
                        term.span,
                        "`result(create)` and `result(give)` are mutually exclusive",
                    )),
                    None => diags.push(diag::unsupported("function contracts", term.span)),
                }
            }
        } else if c.name == "resume" {
            if c.terms.is_empty() {
                diags.push(diag::unsupported("function contracts", c.span));
            }
            for term in &c.terms {
                let next = match term.path.as_slice() {
                    [s] if s == "local" && term.arguments.is_empty() => {
                        Some(zil_ir::body::ResumeMode::Local)
                    }
                    [s] if s == "transfer" && term.arguments.is_empty() => {
                        Some(zil_ir::body::ResumeMode::Transfer)
                    }
                    _ => None,
                };
                match next {
                    Some(m) if resume_mode.is_none() || resume_mode == Some(m) => {
                        resume_mode = Some(m);
                    }
                    Some(_) => diags.push(diag::error(
                        diag::RESOURCE_RESULT_MODE,
                        term.span,
                        "`resume(local)` and `resume(transfer)` are mutually exclusive",
                    )),
                    None => diags.push(diag::unsupported("function contracts", term.span)),
                }
            }
        } else if c.name == "effects" {
            for term in &c.terms {
                if matches!(
                    term.path.as_slice(),
                    [s] if (s == "suspend" || s == "io") && term.arguments.is_empty()
                ) {
                    continue;
                }
                if term.path.as_slice() == ["invalidates"] {
                    if !state_contracts
                        .contains(&zil_ir::body::StateContractClause::InvalidationUpperBound)
                    {
                        state_contracts
                            .push(zil_ir::body::StateContractClause::InvalidationUpperBound);
                    }
                    for arg in &term.arguments {
                        if !arg.arguments.is_empty()
                            || arg.path.is_empty()
                            || arg.path.len() > 1 + zil_ir::body::ContractFieldPath::MAX_DEPTH
                        {
                            diags.push(diag::error(
                                diag::RESOURCE_RESULT_MODE,
                                arg.span,
                                "contract `invalidates(...)` target must be a parameter or dotted field path (max depth 4)",
                            ));
                            continue;
                        }
                        let Some(p_idx) = params.iter().position(|p| p.name == arg.path[0]) else {
                            diags.push(diag::error(
                                diag::RESOURCE_RESULT_MODE,
                                arg.span,
                                format!(
                                    "contract `invalidates(...)` references unknown parameter `{}`",
                                    arg.path[0]
                                ),
                            ));
                            continue;
                        };
                        let mut cur_ty = params[p_idx].ty;
                        let mut field_indices = Vec::new();
                        let mut ok = true;
                        for seg in &arg.path[1..] {
                            while let TyData::Ref { pointee, .. }
                            | TyData::Managed(pointee)
                            | TyData::Desc(pointee) = types.data(cur_ty)
                            {
                                cur_ty = *pointee;
                            }
                            if let TyData::Adt { adt, .. } = types.data(cur_ty)
                                && let Some(decl) = adts.get(adt.0 as usize)
                                && decl.variants.len() == 1
                                && let Some((fi, fdecl)) = decl.variants[0]
                                    .fields
                                    .iter()
                                    .enumerate()
                                    .find(|(_, f)| f.name == *seg)
                            {
                                field_indices.push(zil_ir::body::FieldIdx(fi as u32));
                                cur_ty = fdecl.ty;
                            } else {
                                diags.push(diag::error(
                                    diag::RESOURCE_RESULT_MODE,
                                    arg.span,
                                    format!(
                                        "contract `invalidates(...)` references unknown field `{seg}`"
                                    ),
                                ));
                                ok = false;
                                break;
                            }
                        }
                        if ok
                            && let Some(path) =
                                zil_ir::body::ContractFieldPath::from_slice(&field_indices)
                        {
                            state_contracts.push(zil_ir::body::StateContractClause::Invalidates {
                                param: p_idx as u32,
                                path,
                            });
                        }
                    }
                    continue;
                }
                if term.path.as_slice() == ["rollback"] && !term.arguments.is_empty() {
                    for arg in &term.arguments {
                        if let [pname] = arg.path.as_slice()
                            && arg.arguments.is_empty()
                            && let Some(p_idx) = params.iter().position(|p| p.name == *pname)
                        {
                            if protocol_state_domain(params[p_idx].ty, adts, types).is_none() {
                                diags.push(diag::error(
                                    diag::RESOURCE_RESULT_MODE,
                                    arg.span,
                                    format!(
                                        "contract `rollback({pname})` requires a protocol handle parameter"
                                    ),
                                ));
                            } else {
                                state_contracts.push(
                                    zil_ir::body::StateContractClause::AllowsRollback {
                                        param: p_idx as u32,
                                    },
                                );
                            }
                        } else {
                            diags.push(diag::error(
                                diag::RESOURCE_RESULT_MODE,
                                arg.span,
                                "contract `rollback(...)` must name a parameter of this function",
                            ));
                        }
                    }
                    continue;
                }
                diags.push(diag::unsupported("function effect clause", term.span));
            }
        } else if c.name == "requires" {
            for term in &c.terms {
                if term.path.as_slice() == ["apart"] && term.arguments.len() == 2 {
                    let a = &term.arguments[0];
                    let b = &term.arguments[1];
                    if let [aname] = a.path.as_slice()
                        && let [bname] = b.path.as_slice()
                        && a.arguments.is_empty()
                        && b.arguments.is_empty()
                        && let Some(pa) = params.iter().position(|p| p.name == *aname)
                        && let Some(pb) = params.iter().position(|p| p.name == *bname)
                    {
                        if pa == pb {
                            diags.push(diag::error(
                                diag::RESOURCE_RESULT_MODE,
                                term.span,
                                "contract `apart(a, b)` requires two distinct parameters",
                            ));
                        } else {
                            state_contracts.push(
                                zil_ir::body::StateContractClause::RequiresApart {
                                    param_a: pa as u32,
                                    param_b: pb as u32,
                                },
                            );
                        }
                    } else {
                        diags.push(diag::error(
                            diag::RESOURCE_RESULT_MODE,
                            term.span,
                            "contract `apart(a, b)` must name two parameters of this function",
                        ));
                    }
                    continue;
                }
                match parse_state_term(term, params, adts, types, diags) {
                    Some(Some((param, states))) => {
                        state_contracts.push(zil_ir::body::StateContractClause::RequiresState {
                            param,
                            states,
                        });
                    }
                    Some(None) => {}
                    None => diags.push(diag::unsupported("function contracts", term.span)),
                }
            }
        } else if c.name == "provides" {
            for term in &c.terms {
                if term.path.as_slice() == ["retired"] && term.arguments.len() == 1 {
                    let arg = &term.arguments[0];
                    if let [pname] = arg.path.as_slice()
                        && arg.arguments.is_empty()
                        && let Some(param_idx) = params.iter().position(|p| p.name == *pname)
                    {
                        if protocol_state_domain(params[param_idx].ty, adts, types).is_none() {
                            diags.push(diag::error(
                                diag::RESOURCE_RESULT_MODE,
                                params[param_idx].span,
                                format!(
                                    "protocol state contract parameter `{pname}` must be a protocol handle"
                                ),
                            ));
                        } else {
                            state_contracts.push(
                                zil_ir::body::StateContractClause::ProvidesRetired {
                                    param: param_idx as u32,
                                },
                            );
                        }
                        continue;
                    }
                    diags.push(diag::error(
                        diag::RESOURCE_RESULT_MODE,
                        arg.span,
                        "contract `retired(...)` must name a parameter of this function",
                    ));
                } else if term.path.as_slice() == ["state"]
                    && let Some(parsed) = parse_state_term(term, params, adts, types, diags)
                {
                    if let Some((param, states)) = parsed {
                        state_contracts.push(zil_ir::body::StateContractClause::ProvidesState {
                            param,
                            states,
                        });
                    }
                } else if matches!(
                    term.path.as_slice(),
                    [s] if s == "on_pending" || s == "on_ready" || s == "on_ok" || s == "on_err"
                ) && term.arguments.len() == 1
                    && let Some(parsed) =
                        parse_state_term(&term.arguments[0], params, adts, types, diags)
                {
                    if let Some((param, states)) = parsed {
                        let clause = match term.path[0].as_str() {
                            "on_pending" => zil_ir::body::StateContractClause::ProvidesOnPending {
                                param,
                                states,
                            },
                            "on_ready" => {
                                zil_ir::body::StateContractClause::ProvidesOnReady { param, states }
                            }
                            "on_ok" => {
                                zil_ir::body::StateContractClause::ProvidesOnOk { param, states }
                            }
                            _ => zil_ir::body::StateContractClause::ProvidesOnErr { param, states },
                        };
                        state_contracts.push(clause);
                    }
                } else {
                    diags.push(diag::unsupported("function contracts", term.span));
                }
            }
        } else {
            diags.push(diag::unsupported("function contracts", c.span));
        }
    }
    (
        result_mode,
        resume_mode.unwrap_or_default(),
        state_contracts,
    )
}

/// Whether `ty` implements the built-in `StableAddr` contract (`zil_scope.md §6.1`):
/// moving the owner does not move the borrowed heap/indirect payload, and
/// shared borrows observe a stable address.
pub(crate) fn is_stable_addr(ty: Ty, types: &Types, adts: &[AdtDecl]) -> bool {
    match types.data(ty) {
        TyData::Opaque(
            OpaqueKind::ByteBuffer
            | OpaqueKind::OwnedStore(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::Pool(_)
            | OpaqueKind::Vec(_),
        ) => true,
        TyData::OwnedDyn { .. } => true,
        TyData::Managed(inner) | TyData::Desc(inner) => is_stable_addr(*inner, types, adts),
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
        | TyData::Union(_)
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::Dyn { .. }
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
        ast::TypeKind::Tuple(tys) | ast::TypeKind::Union(tys) | ast::TypeKind::Impl(tys) => {
            for ty in tys {
                collect_ref_sources_in_type(ty, out);
            }
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_ref_sources_in_type(ok, out);
            collect_ref_sources_in_type(err, out);
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                collect_ref_sources_in_type(p, out);
            }
            collect_ref_sources_in_type(result, out);
        }
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
        }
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

/// Resolves ZIL 2.0 `with ...` contracts (`zil_scope.md §7.3–§7.4`, `§12 L518–519, L551`)
/// into IR `StateContractClause` entries verified independently by `zil-solve` and `zil-check`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_with_contract(
    with_contract: Option<&ast::Contract>,
    is_pub: bool,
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
                    Some(AdtKind::Record | AdtKind::Package | AdtKind::Resource)
                )
            {
                Some((*mutable, *adt))
            } else {
                None
            }
        });

    let mut saw_self_contract = false;
    if let Some(contract) = with_contract {
        for item in &contract.items {
            match item {
                ast::ContractItem::Sync(_) => {
                    if !state_contracts.contains(&StateContractClause::SyncOnly) {
                        state_contracts.push(StateContractClause::SyncOnly);
                    }
                }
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
                            let (write, place) = match &access.mode {
                                ast::AccessMode::Read => (false, false),
                                ast::AccessMode::Write => (true, true),
                                ast::AccessMode::Fields(fas) => (
                                    fas.iter().any(|fa| {
                                        matches!(fa, ast::FieldAccess::Field { unique: true, .. })
                                    }),
                                    fas.iter()
                                        .any(|fa| matches!(fa, ast::FieldAccess::Place(_))),
                                ),
                            };
                            state_contracts.push(StateContractClause::ScopeAccess {
                                scope_region: ridx as u32,
                                write,
                                place,
                            });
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
    let scope: Vec<String> = generics.iter().map(|g| g.name.clone()).collect();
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
    let mut params = Vec::new();
    for p in &f.params {
        let raw_ty = resolve_type_full(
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
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        });
        let ty = if p.give {
            if let Some(m) = promote_carrier_or_error_ok(raw_ty, types) {
                m
            } else {
                diags.push(diag::error(
                    diag::GIVE_TYPE,
                    p.span,
                    "`give` parameter must have a managed resource or `E!Managed` type",
                ));
                types.error()
            }
        } else {
            raw_ty
        };
        params.push(ParamInfo {
            name: p.name.clone(),
            ty,
            span: p.span,
        });
    }
    let (result_mode, resume_mode, mut state_contracts) =
        parse_fn_contracts(&f.contract, &params, adts, types, diags);
    let is_pub = modules[mid.0 as usize].publics.contains(&f.name);
    resolve_with_contract(
        f.with_contract.as_ref(),
        is_pub,
        &params,
        &region_params,
        adts,
        types,
        &mut state_contracts,
        diags,
    );
    let raw_result = match &f.return_type {
        Some(t) => resolve_type_full(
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
            types,
        )
        .unwrap_or_else(|d| {
            diags.push(d);
            types.error()
        }),
        None => types.unit(),
    };
    let result = match result_mode {
        ResultMode::Default => raw_result,
        ResultMode::Create | ResultMode::Give => {
            if let Some(m) = promote_carrier_or_error_ok(raw_result, types) {
                m
            } else {
                diags.push(diag::error(
                    diag::RESOURCE_RESULT_MODE,
                    f.span,
                    "`result(create)`/`result(give)` requires a managed resource or `E!Managed` return type",
                ));
                types.error()
            }
        }
    };
    let result_scope_param =
        detect_result_scope_param(&params, result, implicit_result_scope, types);
    FnDecl {
        module: mid,
        name: qualify(&modules[mid.0 as usize].path, &f.name),
        generics,
        region_params,
        params,
        result,
        self_ty: None,
        role: FnRoleSpec::Normal,
        resume_mode,
        state_contracts,
        result_scope_param,
        placing_scope_params: Vec::new(),
        task_scope_params: Vec::new(),
        ast: f,
    }
}

pub(super) fn is_c_abi_param(ty: Ty, types: &Types) -> bool {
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

pub(super) fn is_c_abi_pod_pointee(
    ty: Ty,
    types: &Types,
    adts: &[AdtDecl],
    seen: &mut Vec<AdtRef>,
) -> bool {
    if is_c_abi_param(ty, types) {
        return true;
    }
    if let TyData::Array { element, .. } = *types.data(ty) {
        return is_c_abi_pod_pointee(element, types, adts, seen);
    }
    if let TyData::Adt {
        adt, args, regions, ..
    } = types.data(ty)
    {
        if !args.is_empty() || !regions.is_empty() {
            return false;
        }
        if seen.contains(adt) {
            return false;
        }
        let Some(decl) = adts.get(adt.0 as usize) else {
            return false;
        };
        if decl.kind != AdtKind::Record || decl.user_drop || decl.variants.len() != 1 {
            return false;
        }
        seen.push(*adt);
        let ok = decl.variants[0]
            .fields
            .iter()
            .all(|f| is_c_abi_pod_pointee(f.ty, types, adts, seen));
        seen.pop();
        return ok;
    }
    false
}

pub(super) fn is_c_abi_noescape_param(ty: Ty, types: &Types, adts: &[AdtDecl]) -> bool {
    let TyData::Ref { pointee, .. } = *types.data(ty) else {
        return false;
    };
    let mut seen = Vec::new();
    is_c_abi_pod_pointee(pointee, types, adts, &mut seen)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_foreign(
    mid: ModIdx,
    abi: &str,
    f: &ast::Function,
    span: Span,
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    adt_kinds: &[AdtKind],
    adts: &[AdtDecl],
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
    let mut noescape_params: Vec<u32> = Vec::new();
    let mut callback_role: Option<zil_ir::body::ForeignCallbackRole> = None;
    let mut thread_async_driver_transfer = false;
    for c in &f.contract {
        if c.name == "provides" {
            for term in &c.terms {
                if term.path == ["noescape"] && term.arguments.len() == 1 {
                    if let [pname] = term.arguments[0].path.as_slice()
                        && let Some(idx) = f.params.iter().position(|p| p.name == *pname)
                    {
                        let idx = idx as u32;
                        if !noescape_params.contains(&idx) {
                            noescape_params.push(idx);
                        }
                    } else {
                        diags.push(diag::error(
                            diag::FFI_DECLARATION,
                            term.span,
                            "noescape must name a parameter of this extern function",
                        ));
                    }
                } else if term.arguments.is_empty() && term.path.as_slice() == ["static_callbacks"]
                {
                    continue;
                } else if term.arguments.is_empty()
                    && term.path.as_slice() == ["thread_async_driver_transfer"]
                {
                    thread_async_driver_transfer = true;
                } else if term.arguments.is_empty()
                    && let [s] = term.path.as_slice()
                    && let Some(role) = match s.as_str() {
                        "async_callback_register" => {
                            Some(zil_ir::body::ForeignCallbackRole::AsyncRegister)
                        }
                        "async_callback_request_close" => {
                            Some(zil_ir::body::ForeignCallbackRole::AsyncRequestClose)
                        }
                        "async_callback_poll_drain" => {
                            Some(zil_ir::body::ForeignCallbackRole::AsyncPollDrain)
                        }
                        "thread_async_callback_register" => {
                            Some(zil_ir::body::ForeignCallbackRole::ThreadAsyncRegister)
                        }
                        "thread_async_callback_request_close" => {
                            Some(zil_ir::body::ForeignCallbackRole::ThreadAsyncRequestClose)
                        }
                        "thread_async_callback_poll_drain" => {
                            Some(zil_ir::body::ForeignCallbackRole::ThreadAsyncPollDrain)
                        }
                        "scoped_callback_register" => {
                            Some(zil_ir::body::ForeignCallbackRole::ScopedRegister)
                        }
                        "scoped_callback_close" => {
                            Some(zil_ir::body::ForeignCallbackRole::ScopedClose)
                        }
                        _ => None,
                    }
                {
                    if let Some(prev) = callback_role
                        && prev != role
                    {
                        diags.push(diag::error(
                            diag::FFI_DECLARATION,
                            term.span,
                            "extern function cannot declare conflicting callback provider roles",
                        ));
                    } else {
                        callback_role = Some(role);
                    }
                } else {
                    diags.push(diag::unsupported("extern contract clause", term.span));
                }
            }
        } else if c.name == "effects" {
            for term in &c.terms {
                if term.path != ["ffi"] || !term.arguments.is_empty() {
                    diags.push(diag::unsupported("extern effect clause", term.span));
                }
            }
        } else {
            diags.push(diag::unsupported("extern contract clause", c.span));
        }
    }
    let mut params = Vec::new();
    for (idx, p) in f.params.iter().enumerate() {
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
        let noescape = noescape_params.contains(&(idx as u32));
        let ok = !p.give
            && (is_c_abi_param(ty, types)
                || (noescape && is_c_abi_noescape_param(ty, types, adts)));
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
    if let Some(zil_ir::body::ForeignCallbackRole::ScopedRegister) = callback_role {
        let handle_ty = types.intern(TyData::Opaque(OpaqueKind::ForeignHandle));
        let i32_ty = types.intern(TyData::Int(IntTy::I32));
        let i64_ty = types.intern(TyData::Int(IntTy::I64));
        let cb_ty = types.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
            params: vec![handle_ty, i32_ty],
            result: i64_ty,
        }));
        if params.as_slice() != [cb_ty, handle_ty] || result != handle_ty {
            diags.push(diag::error(
                diag::FFI_DECLARATION,
                span,
                "scoped_callback_register must have signature `extern \"C\" fn(extern \"C\" fn(c_handle, i32) -> i64, c_handle) -> c_handle`",
            ));
        }
    } else if let Some(zil_ir::body::ForeignCallbackRole::ScopedClose) = callback_role {
        let handle_ty = types.intern(TyData::Opaque(OpaqueKind::ForeignHandle));
        if params.as_slice() != [handle_ty] || !matches!(types.data(result), TyData::Unit) {
            diags.push(diag::error(
                diag::FFI_DECLARATION,
                span,
                "scoped_callback_close must have signature `extern \"C\" fn(c_handle)`",
            ));
        }
    }
    ForeignDeclInfo {
        name: f.name.clone(),
        symbol: f.name.clone(),
        params,
        noescape_params,
        callback_role,
        thread_async_driver_transfer,
        result,
        span,
    }
}
