use super::*;

pub(super) fn collect_impl<'a>(
    mid: ModIdx,
    imp: &'a ast::ImplBlock,
    span: Span,
    items: &mut Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    if imp.negative {
        let Some(t) = &imp.trait_type else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                span,
                "negative `impl` requires a capability trait (`!Send` or `!Share`)",
            ));
            return;
        };
        let is_send_or_share = if let ast::TypeKind::Named { path, args } = &t.kind
            && args.is_empty()
        {
            match path.as_slice() {
                [s] if s == "Send" => Some("Send"),
                [s] if s == "Share" => Some("Share"),
                _ => None,
            }
        } else {
            None
        };
        let Some(cap_name) = is_send_or_share else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                t.span,
                "only `impl !Send` and `impl !Share` are supported as negative trait implementations",
            ));
            return;
        };
        if !imp.members.is_empty() || imp.receiver_default.is_some() {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                span,
                format!("`impl !{cap_name}` must have an empty body"),
            ));
            return;
        }
        let ast::TypeKind::Named { path, .. } = &imp.target.kind else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                imp.target.span,
                format!("`impl !{cap_name}` target must be a local type name"),
            ));
            return;
        };
        let target_adt = if path.len() == 1 {
            match items.modules[mid.0 as usize].names.get(&path[0]) {
                Some(ItemRef::Adt(adt)) => Some(*adt),
                _ => None,
            }
        } else {
            None
        };
        let Some(target_adt) = target_adt else {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                imp.target.span,
                format!(
                    "`impl !{cap_name}` target must be a local `struct`, `enum`, or `resource`"
                ),
            ));
            return;
        };
        if cap_name == "Send" {
            items.adts[target_adt.0 as usize].not_send = true;
        } else {
            items.adts[target_adt.0 as usize].not_share = true;
        }
        return;
    }
    if let Some(t) = &imp.trait_type
        && let ast::TypeKind::Named { path, .. } = &t.kind
        && let [trait_name] = path.as_slice()
    {
        if let Some(repl) = legacy_trait_replacement(trait_name) {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                t.span,
                format!(
                    "legacy trait `{trait_name}` has been renamed; `{repl}` is a compiler-derived capability trait and cannot be explicitly implemented"
                ),
            ));
            return;
        }
        if trait_name != "Linear"
            && (is_reserved_capability_trait(trait_name)
                || matches!(
                    trait_name.as_str(),
                    "Copy" | "ClosedEnvironment" | "ThreadCallable"
                ))
        {
            diags.push(diag::error(
                diag::GENERIC_BOUND,
                t.span,
                format!(
                    "`{trait_name}` is a compiler-derived capability trait and cannot be explicitly implemented"
                ),
            ));
            return;
        }
    }
    let is_linear = matches!(
        &imp.trait_type,
        Some(t) if matches!(&t.kind, ast::TypeKind::Named { path, args } if path == &["Linear"] && args.is_empty())
    );
    if is_linear {
        collect_linear_impl(mid, imp, span, items, types, diags);
        return;
    }
    let is_drop = matches!(
        &imp.trait_type,
        Some(t) if matches!(&t.kind, ast::TypeKind::Named { path, args } if path == &["Drop"] && args.is_empty())
    );
    if !is_drop {
        collect_trait_impl(mid, imp, span, items, types, diags);
        return;
    }
    if imp
        .generics
        .iter()
        .any(|gp| gp.kind != ast::GenericParamKind::Scope)
        || !imp.where_clause.is_empty()
        || imp.receiver_default.is_some()
    {
        diags.push(diag::error(
            diag::DROP_BINDING,
            span,
            "`impl Drop` cannot declare type/const generics, where clauses or receiver defaults",
        ));
        return;
    }
    let ast::TypeKind::Named { path, args } = &imp.target.kind else {
        diags.push(diag::error(
            diag::DROP_BINDING,
            imp.target.span,
            "`impl Drop` target must be a local `resource` name",
        ));
        return;
    };
    let impl_region_params: Vec<String> = imp
        .generics
        .iter()
        .filter_map(|gp| {
            if gp.kind == ast::GenericParamKind::Scope {
                Some(gp.name.clone())
            } else {
                None
            }
        })
        .collect();
    let impl_has_non_region = imp
        .generics
        .iter()
        .any(|gp| gp.kind != ast::GenericParamKind::Scope);
    let target_args_regions_only = args.iter().all(|a| matches!(a, ast::GenericArg::Scope(_)));
    if path.len() != 1 || impl_has_non_region || (!args.is_empty() && !target_args_regions_only) {
        diags.push(diag::error(
            diag::DROP_BINDING,
            imp.target.span,
            "`impl Drop` target must be a local `struct` or `resource` name",
        ));
        return;
    }
    let target_adt = match items.modules[mid.0 as usize].names.get(&path[0]) {
        Some(ItemRef::Adt(adt)) if items.adts[adt.0 as usize].kind == AdtKind::Record => {
            if !items.adts[adt.0 as usize].generics.is_empty() {
                diags.push(diag::error(
                    diag::DROP_BINDING,
                    imp.target.span,
                    "`impl Drop` target type cannot be generic over type parameters",
                ));
                return;
            }
            *adt
        }
        Some(
            ItemRef::Adt(_)
            | ItemRef::Fn(_)
            | ItemRef::Foreign(_)
            | ItemRef::Trait(_)
            | ItemRef::TypeAlias(_, _)
            | ItemRef::Const(_),
        )
        | None => {
            diags.push(diag::error(
                diag::DROP_BINDING,
                imp.target.span,
                "`impl Drop` is only allowed for a local `struct` or `resource` type",
            ));
            return;
        }
    };
    if items.adts[target_adt.0 as usize].is_linear {
        diags.push(diag::error(
            diag::DROP_BINDING,
            span,
            format!(
                "type `{}` implements `Linear` and cannot also implement `Drop`",
                items.adts[target_adt.0 as usize].name
            ),
        ));
        return;
    }
    if items.adts[target_adt.0 as usize].user_drop {
        diags.push(diag::error(
            diag::DROP_DUPLICATE,
            span,
            format!(
                "duplicate `impl Drop` for `{}`",
                items.adts[target_adt.0 as usize].name
            ),
        ));
        return;
    }
    let is_record = items.adts[target_adt.0 as usize].kind == AdtKind::Record;
    let [member] = imp.members.as_slice() else {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            span,
            if is_record {
                "`impl Drop` must contain exactly `fn drop(self~)`"
            } else {
                "`impl Drop` must contain exactly `fn drop(self: Self)`"
            },
        ));
        return;
    };
    let ast::ItemKind::Function(f) = &member.kind else {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            member.span,
            "`impl Drop` may only contain `fn drop(...)`",
        ));
        return;
    };
    if f.name != "drop"
        || !f.generics.is_empty()
        || !f.where_clause.is_empty()
        || f.params.len() != 1
    {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            f.span,
            if is_record {
                "`impl Drop` entry must be `fn drop(self~)`"
            } else {
                "`impl Drop` entry must be `fn drop(self: Self)`"
            },
        ));
        return;
    }
    let adt_region_count = items.adts[target_adt.0 as usize].region_params as usize;
    let payload_regions: Vec<Option<u32>> = if args.is_empty() {
        (0..adt_region_count).map(|i| Some(i as u32)).collect()
    } else {
        args.iter()
            .map(|a| match a {
                ast::GenericArg::Scope(sr) => sr
                    .as_single_name()
                    .and_then(|name| impl_region_params.iter().position(|r| r == name))
                    .map(|i| i as u32),
                ast::GenericArg::Type(_)
                | ast::GenericArg::Const(_)
                | ast::GenericArg::AssociatedBinding(_) => None,
            })
            .collect()
    };
    let payload_ty = types.intern_adt(target_adt, Vec::new(), payload_regions);
    let expected_self = types.intern(TyData::Ref {
        region: None,
        mutable: true,
        pointee: payload_ty,
    });
    let self_subst_ty = if is_record { payload_ty } else { expected_self };
    let bare_scope = items.adts[target_adt.0 as usize]
        .scope_addr
        .map(|addr| BareScopeDefault {
            scope: None,
            addr: ScopeAddrSpec::Concrete(addr),
        });
    let p = &f.params[0];
    let p_ty = resolve_type_full(
        &p.ty,
        mid,
        &[],
        &impl_region_params,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        &items.adt_implicit_scope,
        Some(self_subst_ty),
        None,
        bare_scope,
        &[],
        types,
    )
    .unwrap_or_else(|d| {
        diags.push(d);
        types.error()
    });
    let ret_ty = match &f.return_type {
        Some(t) => resolve_type_full(
            t,
            mid,
            &[],
            &impl_region_params,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adt_implicit_scope,
            Some(self_subst_ty),
            None,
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
    if p.name != "self" || p_ty != expected_self || !matches!(types.data(ret_ty), TyData::Unit) {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            f.span,
            if is_record {
                "`impl Drop` entry for a `struct` must be `fn drop(self~)` returning unit"
            } else {
                "`impl Drop` entry must be `fn drop(self: Self)` returning unit"
            },
        ));
        return;
    }
    let mut state_contracts = Vec::new();
    let drop_params = vec![ParamInfo {
        mutable: p.mutable,
        name: p.name.clone(),
        ty: expected_self,
        span: p.span,
    }];
    resolve_with_contract(
        f.with_contract.as_ref(),
        false,
        mid,
        &items.modules,
        &items.mod_by_path,
        &drop_params,
        &impl_region_params,
        &items.adts,
        types,
        &mut state_contracts,
        diags,
    );
    if decls::contract_has_trust(f.with_contract.as_ref()) {
        diags.push(diag::error(
            diag::TYPE_MISMATCH,
            f.span,
            "`Drop.drop` cannot declare `with trust` because destructors run implicitly",
        ));
    }
    let sync_only = decls::contract_has_sync(f.with_contract.as_ref());
    items.adts[target_adt.0 as usize].user_drop = true;
    let drop_name = format!("{}.$drop", items.adts[target_adt.0 as usize].name);
    items.fns.push(FnDecl {
        module: mid,
        name: drop_name,
        generics: Vec::new(),
        explicit_generic_count: 0,
        region_params: impl_region_params,
        params: drop_params,
        result: types.unit(),
        opaque_return_bounds: None,
        self_ty: Some(self_subst_ty),
        role: FnRoleSpec::Drop(target_adt),
        resume_mode: zil_ir::body::ResumeMode::Local,
        state_contracts,
        requires_trust: false,
        sync_only,
        result_scope_param: None,
        placing_scope_params: Vec::new(),
        task_scope_params: Vec::new(),
        must_use: None,
        ast: f,
    });
}

pub(super) fn collect_linear_impl<'a>(
    mid: ModIdx,
    imp: &'a ast::ImplBlock,
    span: Span,
    items: &mut Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    if !imp.generics.is_empty() || !imp.where_clause.is_empty() || imp.receiver_default.is_some() {
        diags.push(diag::error(
            diag::DROP_BINDING,
            span,
            "`impl Linear` cannot declare generics, where clauses or receiver defaults",
        ));
        return;
    }
    let ast::TypeKind::Named { path, args } = &imp.target.kind else {
        diags.push(diag::error(
            diag::DROP_BINDING,
            imp.target.span,
            "`impl Linear` target must be a local `struct`, `enum`, or `resource` name",
        ));
        return;
    };
    if path.len() != 1 || !args.is_empty() {
        diags.push(diag::error(
            diag::DROP_BINDING,
            imp.target.span,
            "`impl Linear` target must be a local non-generic type name",
        ));
        return;
    }
    let target_adt = match items.modules[mid.0 as usize].names.get(&path[0]) {
        Some(ItemRef::Adt(adt))
            if matches!(
                items.adts[adt.0 as usize].kind,
                AdtKind::Record | AdtKind::Enum
            ) =>
        {
            if !items.adts[adt.0 as usize].generics.is_empty() {
                diags.push(diag::error(
                    diag::DROP_BINDING,
                    imp.target.span,
                    "`impl Linear` target type cannot be generic",
                ));
                return;
            }
            *adt
        }
        _ => {
            diags.push(diag::error(
                diag::DROP_BINDING,
                imp.target.span,
                "`impl Linear` is only allowed for a local `struct`, `enum`, or `resource` type",
            ));
            return;
        }
    };
    if items.adts[target_adt.0 as usize].user_drop {
        diags.push(diag::error(
            diag::DROP_BINDING,
            span,
            format!(
                "type `{}` implements `Drop` and cannot also implement `Linear`",
                items.adts[target_adt.0 as usize].name
            ),
        ));
        return;
    }
    if items.adts[target_adt.0 as usize].is_linear {
        diags.push(diag::error(
            diag::DROP_DUPLICATE,
            span,
            format!(
                "duplicate `impl Linear` for `{}`",
                items.adts[target_adt.0 as usize].name
            ),
        ));
        return;
    }
    let [member] = imp.members.as_slice() else {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            span,
            "`impl Linear` must contain exactly `fn abandon(self)`",
        ));
        return;
    };
    let ast::ItemKind::Function(f) = &member.kind else {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            member.span,
            "`impl Linear` may only contain `fn abandon(self)`",
        ));
        return;
    };
    if f.name != "abandon"
        || !f.generics.is_empty()
        || !f.where_clause.is_empty()
        || f.params.len() != 1
    {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            f.span,
            "`impl Linear` entry must be `fn abandon(self)`",
        ));
        return;
    }
    let payload_ty = types.intern_adt(target_adt, Vec::new(), Vec::new());
    let expected_self = payload_ty;
    let bare_scope = items.adts[target_adt.0 as usize]
        .scope_addr
        .map(|addr| BareScopeDefault {
            scope: None,
            addr: ScopeAddrSpec::Concrete(addr),
        });
    let p = &f.params[0];
    let p_ty = resolve_type_full(
        &p.ty,
        mid,
        &[],
        &[],
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        &items.adt_implicit_scope,
        Some(expected_self),
        None,
        bare_scope,
        &[],
        types,
    )
    .unwrap_or_else(|d| {
        diags.push(d);
        types.error()
    });
    let ret_ty = match &f.return_type {
        Some(t) => resolve_type_full(
            t,
            mid,
            &[],
            &[],
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adt_implicit_scope,
            Some(expected_self),
            None,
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
    if p.name != "self" || p_ty != expected_self || !matches!(types.data(ret_ty), TyData::Unit) {
        diags.push(diag::error(
            diag::DROP_SIGNATURE,
            f.span,
            "`impl Linear` entry must be `fn abandon(self)` returning unit",
        ));
        return;
    }
    if decls::contract_has_trust(f.with_contract.as_ref()) {
        diags.push(diag::error(
            diag::TYPE_MISMATCH,
            f.span,
            "`Linear.abandon` cannot declare `with trust` because unwind/abandon cleanup runs implicitly",
        ));
    }
    let sync_only = decls::contract_has_sync(f.with_contract.as_ref());
    items.adts[target_adt.0 as usize].is_linear = true;
    let abandon_name = format!("{}.$abandon", items.adts[target_adt.0 as usize].name);
    items.fns.push(FnDecl {
        module: mid,
        name: abandon_name,
        generics: Vec::new(),
        explicit_generic_count: 0,
        region_params: Vec::new(),
        params: vec![ParamInfo {
            mutable: p.mutable,
            name: p.name.clone(),
            ty: expected_self,
            span: p.span,
        }],
        result: types.unit(),
        opaque_return_bounds: None,
        self_ty: Some(expected_self),
        role: FnRoleSpec::Abandon(target_adt),
        resume_mode: zil_ir::body::ResumeMode::Local,
        state_contracts: Vec::new(),
        requires_trust: false,
        sync_only,
        result_scope_param: None,
        placing_scope_params: Vec::new(),
        task_scope_params: Vec::new(),
        must_use: None,
        ast: f,
    });
}

pub(super) fn inherent_target_adt(ty: Ty, types: &Types) -> Option<AdtRef> {
    match types.data(ty) {
        TyData::Adt { adt, .. } => Some(*adt),
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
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
        | TyData::Var(_)
        | TyData::Error => None,
    }
}

pub(super) fn inherent_targets_overlap(a: Ty, b: Ty, types: &Types) -> bool {
    if a == b {
        return true;
    }
    let ua = match *types.data(a) {
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Adt { .. }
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
        | TyData::Var(_)
        | TyData::Error => a,
    };
    let ub = match *types.data(b) {
        TyData::Unit
        | TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Adt { .. }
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
        | TyData::Var(_)
        | TyData::Error => b,
    };
    if ua == ub {
        return true;
    }
    if let (
        TyData::Adt {
            adt: a1,
            args: args1,
            ..
        },
        TyData::Adt {
            adt: a2,
            args: args2,
            ..
        },
    ) = (types.data(ua), types.data(ub))
    {
        return a1 == a2
            && args1.len() == args2.len()
            && args1.iter().zip(args2.iter()).all(|(&x, &y)| {
                x == y
                    || matches!(types.data(x), TyData::Param(_))
                    || matches!(types.data(y), TyData::Param(_))
            });
    }
    false
}

pub(super) fn inherent_target_label(ty: Ty, items: &Items<'_>, types: &Types) -> String {
    match types.data(ty) {
        TyData::Adt { adt, .. } => items.adts[adt.0 as usize].name.clone(),
        TyData::Int(it) => format!("{it:?}").to_lowercase(),
        TyData::Float(ft) => format!("{ft:?}").to_lowercase(),
        TyData::Bool => "bool".to_string(),
        TyData::Unit => "()".to_string(),
        TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Never
        | TyData::Tuple(_)
        | TyData::Array { .. }
        | TyData::ArrayConst { .. }
        | TyData::Slice(_)
        | TyData::Ref { .. }
        | TyData::RawPtr { .. }
        | TyData::ScopePtr { .. }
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
        | TyData::Var(_)
        | TyData::Union { .. }
        | TyData::Error => "impl".to_string(),
    }
}

pub(super) fn collect_inherent_impl<'a>(
    mid: ModIdx,
    imp: &'a ast::ImplBlock,
    items: &mut Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let (mut impl_generics, impl_lifetimes) = type_generics(
        mid,
        &imp.generics,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        types,
        diags,
    );
    let scope: Vec<String> = impl_generics.iter().map(|g| g.name.clone()).collect();
    for clause in &imp.where_clause {
        match &clause.subject {
            ast::BoundSubject::Type(sub_ty) => {
                if let ast::TypeKind::Named { path, args } = &sub_ty.kind
                    && args.is_empty()
                    && let [pname] = path.as_slice()
                    && let Some(g_idx) = impl_generics.iter().position(|g| g.name == *pname)
                {
                    for b in &clause.bounds {
                        if let Some(c) = resolve_callable_bound(
                            b,
                            Some(g_idx as u32),
                            mid,
                            &scope,
                            &impl_lifetimes,
                            &items.modules,
                            &items.mod_by_path,
                            &items.adt_kinds,
                            None,
                            types,
                            diags,
                        ) {
                            if let Some(existing) = &impl_generics[g_idx].callable
                                && existing != &c
                            {
                                diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    b.span,
                                    format!(
                                        "ambiguous multiple callable bounds on `{}`",
                                        impl_generics[g_idx].name
                                    ),
                                ));
                            } else {
                                impl_generics[g_idx].callable = Some(c);
                            }
                            continue;
                        }
                        if let ast::TypeKind::Named { path, args } = &b.kind {
                            if args.is_empty() && path == &["Copy"] {
                                impl_generics[g_idx].copy = true;
                            } else if args.is_empty()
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
                                continue;
                            } else if args.is_empty()
                                && matches!(path.as_slice(), [s] if is_builtin_marker_bound(s))
                            {
                                continue;
                            } else if let Some(ItemRef::Trait(tr)) =
                                lookup_item_in(&items.modules, &items.mod_by_path, mid, path)
                            {
                                let mut targs = Vec::new();
                                for a in args {
                                    if let ast::GenericArg::Type(t) = a {
                                        targs.push(
                                            resolve_type_in(
                                                t,
                                                mid,
                                                &scope,
                                                &items.modules,
                                                &items.mod_by_path,
                                                &items.adt_kinds,
                                                None,
                                                None,
                                                types,
                                            )
                                            .unwrap_or_else(|d| {
                                                diags.push(d);
                                                types.error()
                                            }),
                                        );
                                    } else {
                                        diags.push(diag::unsupported(
                                            "non-type trait bound argument",
                                            b.span,
                                        ));
                                    }
                                }
                                impl_generics[g_idx].traits.push(TraitBound {
                                    trait_ref: tr,
                                    trait_args: targs,
                                    assoc_bindings: Vec::new(),
                                });
                            } else {
                                diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    b.span,
                                    format!("unknown bound `{}`", path.join(".")),
                                ));
                            }
                        } else {
                            diags.push(diag::unsupported("non-named generic bound", b.span));
                        }
                    }
                } else {
                    diags.push(diag::unsupported(
                        "where clause on non-parameter type",
                        clause.span,
                    ));
                }
            }
            ast::BoundSubject::Scope(_) => {
                diags.push(diag::unsupported(
                    "scope where clause on inherent impl",
                    clause.span,
                ));
            }
        }
    }
    let target = resolve_type_full(
        &imp.target,
        mid,
        &scope,
        &impl_lifetimes,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        &items.adt_implicit_scope,
        None,
        None,
        None,
        &[],
        types,
    )
    .unwrap_or_else(|d| {
        diags.push(d);
        types.error()
    });
    match types.data(target) {
        TyData::Error => return,
        TyData::Adt { .. } | TyData::Int(_) | TyData::Float(_) | TyData::Bool | TyData::Unit => {}
        TyData::Type
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Never
        | TyData::Tuple(_)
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
        | TyData::Var(_)
        | TyData::Union { .. } => {
            diags.push(diag::unsupported(
                "inherent impl for this target type",
                imp.target.span,
            ));
            return;
        }
    }
    let target_label = inherent_target_label(target, items, types);
    let target_adt = inherent_target_adt(target, types);
    let mut impl_lifetimes = impl_lifetimes;
    let mut target = target;
    let host_bare_scope = if let Some(adt) = target_adt {
        let decl = &items.adts[adt.0 as usize];
        if let Some(addr) = decl.scope_addr {
            Some(BareScopeDefault {
                scope: None,
                addr: ScopeAddrSpec::Concrete(addr),
            })
        } else if decl.implicit_scope_param {
            let r_idx = impl_lifetimes.len() as u32;
            impl_lifetimes.push("__implicit_scope".to_string());
            if let TyData::Adt { adt: a, args, .. } = types.data(target).clone() {
                target = types.intern_adt_scoped(
                    a,
                    args,
                    vec![Some(r_idx)],
                    vec![ScopeAddrSpec::Param(r_idx)],
                );
            }
            Some(BareScopeDefault {
                scope: Some(r_idx),
                addr: ScopeAddrSpec::Param(r_idx),
            })
        } else {
            None
        }
    } else {
        None
    };
    let impl_generic_count = impl_generics.len();
    let mut methods: Vec<InherentMethodDecl> = Vec::new();
    for m in &imp.members {
        match &m.kind {
            ast::ItemKind::Function(f) => {
                let dup_in_block = methods.iter().any(|em| em.name == f.name);
                let dup_in_inline = target_adt.is_some_and(|adt| {
                    items.adts[adt.0 as usize]
                        .methods
                        .iter()
                        .any(|em| em.name == f.name)
                });
                let dup_in_other = items.inherent_impls.iter().any(|existing| {
                    inherent_targets_overlap(existing.target, target, types)
                        && existing.methods.iter().any(|em| em.name == f.name)
                });
                if dup_in_block || dup_in_inline || dup_in_other {
                    diags.push(diag::error(
                        diag::NAME_DUPLICATE,
                        m.span,
                        format!(
                            "method `{}` is declared more than once on `{target_label}`",
                            f.name
                        ),
                    ));
                    continue;
                }
                let (method_generics, method_lifetimes) = type_generics_in_scope(
                    mid,
                    &f.generics,
                    &scope,
                    &impl_lifetimes,
                    &items.modules,
                    &items.mod_by_path,
                    &items.adt_kinds,
                    types,
                    diags,
                );
                let mut combined_generics = impl_generics.clone();
                combined_generics.extend(method_generics);
                let mut combined_lifetimes = impl_lifetimes.clone();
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
                    Some(target),
                    types,
                    diags,
                );
                let fn_ref = FnRef(items.fns.len() as u32);
                let mut params = Vec::with_capacity(f.params.len() + 1);
                if f.params.first().map(|p| p.name.as_str()) != Some("self")
                    && let Some(recv_p) = &imp.receiver_default
                {
                    let recv_ty = resolve_type_full(
                        &recv_p.ty,
                        mid,
                        &combined_scope,
                        &combined_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        &items.adt_implicit_scope,
                        Some(target),
                        None,
                        bare_scope,
                        &[],
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    params.push(ParamInfo {
                        mutable: recv_p.mutable,
                        name: "self".into(),
                        ty: recv_ty,
                        span: recv_p.span,
                    });
                }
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
                        Some(target),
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
                let raw_result = match &f.return_type {
                    Some(t) => resolve_type_full_ext(
                        t,
                        mid,
                        &combined_scope,
                        &combined_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        &items.adt_implicit_scope,
                        Some(target),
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
                let has_self = params.first().is_some_and(|p| p.name == "self");
                let mut state_contracts = Vec::new();
                resolve_with_contract(
                    f.with_contract.as_ref(),
                    m.public,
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
                let requires_trust = decls::contract_has_trust(f.with_contract.as_ref());
                let sync_only = decls::contract_has_sync(f.with_contract.as_ref());
                items.fns.push(FnDecl {
                    module: mid,
                    name: format!("{target_label}::{}", f.name),
                    generics: combined_generics,
                    explicit_generic_count,
                    region_params: combined_lifetimes,
                    params,
                    result,
                    opaque_return_bounds,
                    self_ty: Some(target),
                    role: FnRoleSpec::Normal,
                    resume_mode: zil_ir::body::ResumeMode::Local,
                    state_contracts,
                    requires_trust,
                    sync_only,
                    result_scope_param,
                    placing_scope_params: Vec::new(),
                    task_scope_params: Vec::new(),
                    must_use: decls::parse_must_use_attr(&m.attributes, diags),
                    ast: f,
                });
                methods.push(InherentMethodDecl {
                    name: f.name.clone(),
                    fn_ref,
                    public: m.public,
                    has_self,
                    impl_generic_count,
                    module: mid,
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
                diags.push(diag::unsupported("non-function impl member", m.span));
            }
        }
    }
    items.inherent_impls.push(InherentImplDecl {
        generics: impl_generics,
        target,
        methods,
    });
}

pub(super) fn collect_trait_impl<'a>(
    mid: ModIdx,
    imp: &'a ast::ImplBlock,
    span: Span,
    items: &mut Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) {
    let Some(trait_ty) = &imp.trait_type else {
        collect_inherent_impl(mid, imp, items, types, diags);
        return;
    };
    let ast::TypeKind::Named { path, args } = &trait_ty.kind else {
        diags.push(diag::unsupported("non-named trait impl", trait_ty.span));
        return;
    };
    let Some(ItemRef::Trait(trait_ref)) =
        lookup_item_in(&items.modules, &items.mod_by_path, mid, path)
    else {
        if let Some(ItemRef::Trait(private_tr)) =
            lookup_private_item_in(&items.modules, &items.mod_by_path, mid, path)
        {
            let tr_span = items.traits[private_tr.0 as usize].span;
            let mut d = diag::error(
                "E-VISIBILITY",
                trait_ty.span,
                format!("trait `{}` is private", path.join(".")),
            )
            .with_reason("private_item")
            .with_origin(zil_base::DiagnosticOrigin::RootCause)
            .with_note("mark the trait `pub trait` in its defining module to implement it here");
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(tr_span),
                None,
                format!("private trait `{}` declared here", path.join(".")),
            );
            diags.push(d);
            return;
        }
        diags.push(
            diag::error(
                diag::NAME_UNRESOLVED,
                trait_ty.span,
                format!("unknown trait `{}`", path.join(".")),
            )
            .with_reason("unknown_trait")
            .with_origin(zil_base::DiagnosticOrigin::RootCause),
        );
        return;
    };
    let (mut impl_generics, impl_lifetimes) = type_generics(
        mid,
        &imp.generics,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        types,
        diags,
    );
    let scope: Vec<String> = impl_generics.iter().map(|g| g.name.clone()).collect();
    let where_bounds = if !imp.where_clause.is_empty() {
        apply_where_clause(
            &imp.where_clause,
            &mut impl_generics,
            &scope,
            &impl_lifetimes,
            mid,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            types,
            diags,
        )
    } else {
        Vec::new()
    };
    let mut trait_args = Vec::new();
    let mut trait_region_args = Vec::new();
    for a in args {
        match a {
            ast::GenericArg::Type(t) => {
                trait_args.push(
                    resolve_type_with_lifetimes(
                        t,
                        mid,
                        &scope,
                        &impl_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        None,
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    }),
                );
            }
            ast::GenericArg::Scope(sr) => {
                let idx = sr
                    .as_single_name()
                    .and_then(|n| impl_lifetimes.iter().rposition(|l| l == n))
                    .map(|i| i as u32);
                if idx.is_none() {
                    diags.push(diag::error(
                        diag::NAME_UNRESOLVED,
                        trait_ty.span,
                        "unresolved trait region in impl header",
                    ));
                }
                trait_region_args.push(idx);
            }
            ast::GenericArg::Const(_) | ast::GenericArg::AssociatedBinding(_) => {
                diags.push(diag::unsupported("non-type trait arguments", trait_ty.span));
            }
        }
    }
    let target = resolve_type_with_lifetimes(
        &imp.target,
        mid,
        &scope,
        &impl_lifetimes,
        &items.modules,
        &items.mod_by_path,
        &items.adt_kinds,
        None,
        None,
        types,
    )
    .unwrap_or_else(|d| {
        diags.push(d);
        types.error()
    });
    let trait_name = items.traits[trait_ref.0 as usize].name.clone();
    let trait_region_count = items.traits[trait_ref.0 as usize].region_params.len();
    if trait_region_args.len() != trait_region_count {
        diags.push(diag::error(
            diag::TYPE_MISMATCH,
            trait_ty.span,
            format!("trait `{trait_name}` expects {trait_region_count} region argument(s)"),
        ));
    }
    let impl_target_label = if let TyData::Adt { adt, .. } = types.data(target) {
        items.adts[adt.0 as usize].name.clone()
    } else {
        let ty_label = crate::build::format_canonical_ty_label(types, items, target);
        let mod_path = &items.modules[mid.0 as usize].path;
        if mod_path.is_empty() {
            ty_label
        } else {
            format!("{mod_path}.{ty_label}")
        }
    };
    let trait_assoc_names = items.traits[trait_ref.0 as usize].assoc_types.clone();
    let mut assoc_types = Vec::new();
    let mut methods = Vec::new();
    let mut provided = HashSet::new();
    for m in &imp.members {
        match &m.kind {
            ast::ItemKind::TypeAlias(ta) => {
                if let Some(val) = &ta.value {
                    let ty = resolve_type_with_lifetimes(
                        val,
                        mid,
                        &scope,
                        &impl_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        Some(target),
                        None,
                        types,
                    )
                    .unwrap_or_else(|d| {
                        diags.push(d);
                        types.error()
                    });
                    assoc_types.push((ta.name.clone(), ty));
                }
            }
            ast::ItemKind::Function(f) => {
                if !provided.insert(f.name.as_str()) {
                    diags.push(diag::error(
                        diag::NAME_DUPLICATE,
                        f.span,
                        format!("duplicate method `{}` in `impl {trait_name}`", f.name),
                    ));
                    continue;
                }
                let (m_generics, m_lifetimes) = type_generics_in_scope(
                    mid,
                    &f.generics,
                    &scope,
                    &impl_lifetimes,
                    &items.modules,
                    &items.mod_by_path,
                    &items.adt_kinds,
                    types,
                    diags,
                );
                let mut fn_generics = impl_generics.clone();
                fn_generics.extend(m_generics);
                let mut fn_scope = scope.clone();
                fn_scope.extend(
                    fn_generics[impl_generics.len()..]
                        .iter()
                        .map(|g| g.name.clone()),
                );
                let mut fn_lifetimes = impl_lifetimes.clone();
                fn_lifetimes.extend(m_lifetimes);
                if !f.where_clause.is_empty() {
                    let _ = apply_where_clause(
                        &f.where_clause,
                        &mut fn_generics,
                        &fn_scope,
                        &fn_lifetimes,
                        mid,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        types,
                        diags,
                    );
                }
                let explicit_generic_count = fn_generics.len();
                let anon_map = desugar_param_anonymous_bounds(
                    &f.params,
                    &mut fn_generics,
                    &mut fn_scope,
                    &fn_lifetimes,
                    mid,
                    &items.modules,
                    &items.mod_by_path,
                    &items.adt_kinds,
                    Some(target),
                    types,
                    diags,
                );
                let fn_ref = FnRef(items.fns.len() as u32);
                let mut params = Vec::new();
                if f.params.first().map(|p| p.name.as_str()) != Some("self")
                    && let Some(tm) = items
                        .traits
                        .get(trait_ref.0 as usize)
                        .and_then(|tr| tr.methods.iter().find(|m| m.name == f.name))
                    && tm.params.len() == f.params.len() + 1
                {
                    let mut subst_vec = trait_args.clone();
                    for j in 0..tm.generics.len() {
                        subst_vec
                            .push(types.intern(TyData::Param((impl_generics.len() + j) as u32)));
                    }
                    let map = generics::impl_method_regions(
                        &trait_region_args,
                        impl_lifetimes.len(),
                        tm.region_params.len(),
                    );
                    let receiver = types.subst_regions(tm.params[0], &map);
                    let self_param_ty = types.subst_with_self(receiver, &subst_vec, target);
                    params.push(ParamInfo {
                        mutable: false,
                        name: "self".into(),
                        ty: self_param_ty,
                        span: f.span,
                    });
                }
                for p in &f.params {
                    let ty = resolve_type_full_ext(
                        &p.ty,
                        mid,
                        &fn_scope,
                        &fn_lifetimes,
                        &items.modules,
                        &items.mod_by_path,
                        &items.adt_kinds,
                        &[],
                        Some(target),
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
                    let ty = qualify_self_assoc(ty, target, trait_ref, &trait_assoc_names, types);
                    params.push(ParamInfo {
                        mutable: p.mutable,
                        name: p.name.clone(),
                        ty,
                        span: p.span,
                    });
                }
                let mut opaque_return_bounds = None;
                let result = match &f.return_type {
                    Some(t) => {
                        let ty = resolve_type_full_ext(
                            t,
                            mid,
                            &fn_scope,
                            &fn_lifetimes,
                            &items.modules,
                            &items.mod_by_path,
                            &items.adt_kinds,
                            &[],
                            Some(target),
                            Some(fn_ref),
                            None,
                            &[],
                            &HashMap::new(),
                            Some(&mut opaque_return_bounds),
                            types,
                        )
                        .unwrap_or_else(|d| {
                            diags.push(d);
                            types.error()
                        });
                        qualify_self_assoc(ty, target, trait_ref, &trait_assoc_names, types)
                    }
                    None => types.unit(),
                };
                let mut state_contracts = Vec::new();
                resolve_with_contract(
                    f.with_contract.as_ref(),
                    true,
                    mid,
                    &items.modules,
                    &items.mod_by_path,
                    &params,
                    &fn_lifetimes,
                    &items.adts,
                    types,
                    &mut state_contracts,
                    diags,
                );
                let impl_requires_trust = decls::contract_has_trust(f.with_contract.as_ref());
                let mut impl_sync_only = decls::contract_has_sync(f.with_contract.as_ref());
                let mut tm_must_use = None;
                let mut tm_requires_trust = false;
                if let Some(tr) = items.traits.get(trait_ref.0 as usize)
                    && let Some(tm) = tr.methods.iter().find(|m| m.name == f.name)
                {
                    tm_must_use = tm.must_use.clone();
                    tm_requires_trust = tm.requires_trust;
                    if impl_requires_trust && !tm.requires_trust {
                        diags.push(diag::error(
                            diag::TYPE_MISMATCH,
                            f.span,
                            format!(
                                "impl method `{}` declares `with trust`, but trait `{}` method `{}` does not declare `with trust`",
                                f.name, trait_name, tm.name
                            ),
                        ));
                    }
                    if tm.sync_only {
                        impl_sync_only = true;
                        if !state_contracts.contains(&zil_ir::body::StateContractClause::SyncOnly) {
                            state_contracts.push(zil_ir::body::StateContractClause::SyncOnly);
                        }
                    }
                    let tr_rcount = tr.region_params.len();
                    for sc in &tm.scope_contracts {
                        let mapped_r = if (sc.scope_region as usize) < tr_rcount {
                            trait_region_args
                                .get(sc.scope_region as usize)
                                .copied()
                                .flatten()
                        } else {
                            Some(impl_lifetimes.len() as u32 + (sc.scope_region - tr_rcount as u32))
                        };
                        if let Some(r) = mapped_r {
                            let mut mapped = sc.clone();
                            mapped.scope_region = r;
                            let clause =
                                zil_ir::body::StateContractClause::ScopeAccess(Box::new(mapped));
                            if !state_contracts.contains(&clause) {
                                state_contracts.push(clause);
                            }
                        }
                    }
                }
                let must_use = decls::parse_must_use_attr(&m.attributes, diags).or(tm_must_use);
                items.fns.push(FnDecl {
                    module: mid,
                    name: format!("{impl_target_label}::{trait_name}::{}", f.name),
                    generics: fn_generics,
                    explicit_generic_count,
                    region_params: fn_lifetimes,
                    params,
                    result,
                    opaque_return_bounds,
                    self_ty: Some(target),
                    role: FnRoleSpec::Normal,
                    resume_mode: zil_ir::body::ResumeMode::Local,
                    state_contracts,
                    requires_trust: impl_requires_trust || tm_requires_trust,
                    sync_only: impl_sync_only,
                    result_scope_param: None,
                    placing_scope_params: Vec::new(),
                    task_scope_params: Vec::new(),
                    must_use,
                    ast: f,
                });
                methods.push((f.name.clone(), fn_ref));
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Meta(_) => {
                diags.push(diag::unsupported("non-function impl member", m.span));
            }
        }
    }
    let trait_module = items.traits[trait_ref.0 as usize].module;
    let trait_span = items.traits[trait_ref.0 as usize].span;
    let mut missing_methods: Vec<(String, Span)> = Vec::new();
    let trait_defaults: Vec<(TraitMethodDecl<'a>, &'a ast::Function)> = items.traits
        [trait_ref.0 as usize]
        .methods
        .iter()
        .filter_map(|tm| {
            if provided.contains(tm.name.as_str()) {
                return None;
            }
            let Some(default_f) = tm.default_ast else {
                missing_methods.push((tm.name.clone(), tm.span));
                return None;
            };
            Some((tm.clone(), default_f))
        })
        .collect();
    if !missing_methods.is_empty() {
        report_missing_trait_methods(&trait_name, trait_span, span, missing_methods, diags);
    }
    for (tm, default_f) in trait_defaults {
        let mname = tm.name;
        let tm_generics = tm.generics;
        let tm_regions = tm.region_params;
        let tm_params = tm.params;
        let tm_result = tm.result;
        let tm_sync_only = tm.sync_only;
        let tm_requires_trust = tm.requires_trust;
        let tm_must_use = tm.must_use;
        let mut subst_vec = trait_args.clone();
        for j in 0..tm_generics.len() {
            subst_vec.push(types.intern(TyData::Param((impl_generics.len() + j) as u32)));
        }
        let mut fn_generics = impl_generics.clone();
        for mg in &tm_generics {
            fn_generics.push(generics::subst_generic_info_with_self(
                mg, &subst_vec, target, types,
            ));
        }
        let map = generics::impl_method_regions(
            &trait_region_args,
            impl_lifetimes.len(),
            tm_regions.len(),
        );
        let mut fn_regions = impl_lifetimes.clone();
        fn_regions.extend(tm_regions);
        let mut params = Vec::with_capacity(tm_params.len());
        for (idx, &pty) in tm_params.iter().enumerate() {
            let pty = types.subst_regions(pty, &map);
            let subst_ty = types.subst_with_self(pty, &subst_vec, target);
            let (pmutable, pname, pspan) = default_f
                .params
                .get(idx)
                .map(|p| (p.mutable, p.name.clone(), p.span))
                .unwrap_or_else(|| (false, "self".into(), default_f.span));
            params.push(ParamInfo {
                mutable: pmutable,
                name: pname,
                ty: subst_ty,
                span: pspan,
            });
        }
        let tm_result = types.subst_regions(tm_result, &map);
        let result = types.subst_with_self(tm_result, &subst_vec, target);
        let fn_ref = FnRef(items.fns.len() as u32);
        let mut state_contracts = Vec::new();
        resolve_with_contract(
            default_f.with_contract.as_ref(),
            true,
            trait_module,
            &items.modules,
            &items.mod_by_path,
            &params,
            &fn_regions,
            &items.adts,
            types,
            &mut state_contracts,
            diags,
        );
        if tm_sync_only && !state_contracts.contains(&zil_ir::body::StateContractClause::SyncOnly) {
            state_contracts.push(zil_ir::body::StateContractClause::SyncOnly);
        }
        let explicit_generic_count = fn_generics.len();
        items.fns.push(FnDecl {
            module: trait_module,
            name: format!("{impl_target_label}::{trait_name}::{mname}"),
            generics: fn_generics,
            explicit_generic_count,
            region_params: fn_regions,
            params,
            result,
            opaque_return_bounds: None,
            self_ty: Some(target),
            role: FnRoleSpec::Normal,
            resume_mode: zil_ir::body::ResumeMode::Local,
            state_contracts,
            requires_trust: tm_requires_trust,
            sync_only: tm_sync_only,
            result_scope_param: None,
            placing_scope_params: Vec::new(),
            task_scope_params: Vec::new(),
            must_use: tm_must_use,
            ast: default_f,
        });
        methods.push((mname, fn_ref));
    }
    items.trait_impls.push(TraitImplDecl {
        trait_ref,
        impl_region_count: impl_lifetimes.len(),
        trait_region_args,
        generics: impl_generics,
        where_bounds,
        trait_args,
        target,
        assoc_types,
        methods,
        span,
    });
}

#[cold]
#[inline(never)]
fn report_missing_trait_methods(
    trait_name: &str,
    trait_span: Span,
    span: Span,
    missing_methods: Vec<(String, Span)>,
    diags: &mut Vec<Diagnostic>,
) {
    let names: Vec<String> = missing_methods.iter().map(|(n, _)| n.clone()).collect();
    let msg = if names.len() == 1 {
        format!(
            "missing required method `{}` in `impl {trait_name}`",
            names[0]
        )
    } else {
        let formatted = names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("missing required methods {formatted} in `impl {trait_name}`")
    };
    let mut d = diag::error(diag::TYPE_MISMATCH, span, msg)
        .with_reason("missing_trait_methods")
        .with_origin(zil_base::DiagnosticOrigin::RootCause)
        .with_missing_items(names);
    d.relate(
        zil_base::DiagnosticRole::DefinedHere,
        Some(trait_span),
        None,
        format!("trait `{trait_name}` declared here"),
    );
    for (mname, mspan) in missing_methods {
        d.relate(
            zil_base::DiagnosticRole::RequiredBy,
            Some(mspan),
            None,
            format!("required method `{mname}` declared here"),
        );
    }
    diags.push(d);
}
