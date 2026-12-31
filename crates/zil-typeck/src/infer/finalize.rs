use super::*;

/// Zonks every type and applies the rules that need closed types.
pub(super) struct Finalizer<'c, 'a> {
    pub(super) items: &'c Items<'a>,
    pub(super) types: &'c mut Types,
    pub(super) diags: &'c mut Vec<Diagnostic>,
    pub(super) generics: &'c [crate::items::GenericInfo],
    pub(super) layout: zil_base::TargetLayout,
    pub(super) explicit_direct: bool,
    pub(super) reported_inference: bool,
    pub(super) reported_linear_generic: std::collections::HashSet<Span>,
}

impl Finalizer<'_, '_> {
    pub(super) fn check_adt_linear_args(&mut self, ty: Ty, span: Span, depth: u32) {
        if depth > 16 {
            return;
        }
        match self.data(ty) {
            TyData::Adt { adt, args, .. } => {
                let maybe_linear = self.items.adt(adt).maybe_linear_params.clone();
                let adt_bounds = self.items.adt(adt).generic_bounds.clone();
                let adt_name = self.items.adt(adt).name.clone();
                let generic_names = self.items.adt(adt).generics.clone();
                for (i, &arg) in args.iter().enumerate() {
                    let allowed = maybe_linear.get(i).copied().unwrap_or(false);
                    if !allowed
                        && self.items.is_linear(arg, self.generics, self.types)
                        && self.reported_linear_generic.insert(span)
                    {
                        let pname = generic_names.get(i).map_or("T", String::as_str);
                        self.diags.push(diag::error(
                            diag::GENERIC_BOUND,
                            span,
                            format!(
                                "linear type argument for `{adt_name}<{pname}>` requires `{pname}: ?Linear`"
                            ),
                        ));
                    }
                    if let Some(gb) = adt_bounds.get(i)
                        && !matches!(self.data(arg), TyData::Error | TyData::Var(_))
                    {
                        let has_extra = gb.copy
                            || gb.send
                            || gb.share
                            || !gb.traits.is_empty()
                            || gb.callable.is_some();
                        if has_extra {
                            let before = self.diags.len();
                            if gb.copy
                                && !self.is_copy(arg)
                                && self.reported_linear_generic.insert(span)
                            {
                                self.diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    span,
                                    format!(
                                        "type argument for `{adt_name}<{}>` must be Copy",
                                        gb.name
                                    ),
                                ));
                            }
                            if gb.send
                                && !self.items.is_send(arg, self.generics, self.types)
                                && self.reported_linear_generic.insert(span)
                            {
                                self.diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    span,
                                    format!(
                                        "type argument for `{adt_name}<{}>` must satisfy `Send`",
                                        gb.name
                                    ),
                                ));
                            }
                            if gb.share
                                && !self.items.is_share(arg, self.generics, self.types)
                                && self.reported_linear_generic.insert(span)
                            {
                                self.diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    span,
                                    format!(
                                        "type argument for `{adt_name}<{}>` must satisfy `Share`",
                                        gb.name
                                    ),
                                ));
                            }
                            if self.diags.len() == before
                                && let Some((want_k, wp, wr)) = &gb.callable
                                && !self.items.satisfies_callable_bound(
                                    arg,
                                    *want_k,
                                    wp,
                                    *wr,
                                    &args,
                                    self.generics,
                                    self.types,
                                )
                                && self.reported_linear_generic.insert(span)
                            {
                                self.diags.push(diag::error(
                                    diag::GENERIC_BOUND,
                                    span,
                                    format!(
                                        "type argument for `{adt_name}<{}>` does not satisfy callable bound",
                                        gb.name
                                    ),
                                ));
                            }
                            if self.diags.len() == before {
                                for bound in &gb.traits {
                                    let inst_bound = crate::items::TraitBound {
                                        trait_ref: bound.trait_ref,
                                        trait_args: bound
                                            .trait_args
                                            .iter()
                                            .map(|t| {
                                                let s = self.types.subst(*t, &args);
                                                self.items.normalize_ty_in_env(
                                                    s,
                                                    self.generics,
                                                    self.types,
                                                )
                                            })
                                            .collect(),
                                        assoc_bindings: bound
                                            .assoc_bindings
                                            .iter()
                                            .map(|(n, t)| {
                                                let s = self.types.subst(*t, &args);
                                                (
                                                    n.clone(),
                                                    self.items.normalize_ty_in_env(
                                                        s,
                                                        self.generics,
                                                        self.types,
                                                    ),
                                                )
                                            })
                                            .collect(),
                                    };
                                    if !self.items.satisfies_trait_bound(
                                        arg,
                                        &inst_bound,
                                        self.generics,
                                        self.types,
                                    ) && self.reported_linear_generic.insert(span)
                                    {
                                        let tname = &self.items.trait_decl(bound.trait_ref).name;
                                        self.diags.push(diag::error(
                                            diag::GENERIC_BOUND,
                                            span,
                                            format!(
                                                "type argument for `{adt_name}<{}>` does not satisfy `{tname}`",
                                                gb.name
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    self.check_adt_linear_args(arg, span, depth + 1);
                }
            }
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
                for e in elems {
                    self.check_adt_linear_args(e, span, depth + 1);
                }
            }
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
            } => self.check_adt_linear_args(element, span, depth + 1),
            TyData::ErrorUnion { ok, err } => {
                self.check_adt_linear_args(ok, span, depth + 1);
                self.check_adt_linear_args(err, span, depth + 1);
            }
            TyData::Opaque(OpaqueKind::AsyncTask { result, .. }) => {
                if self.items.is_linear(result, self.generics, self.types) {
                    self.diags.push(diag::error(
                        diag::TYPE_ARGUMENT,
                        span,
                        "`Task<@s, T>` cannot carry a `Linear` result type (`zil_async.md §4.3`)",
                    ));
                }
                self.check_adt_linear_args(result, span, depth + 1);
            }
            TyData::Opaque(
                OpaqueKind::Pool(e)
                | OpaqueKind::Vec(e)
                | OpaqueKind::VecIntoIter(e)
                | OpaqueKind::Cell(e)
                | OpaqueKind::Mutex(e)
                | OpaqueKind::MutexGuard(e),
            ) => self.check_adt_linear_args(e, span, depth + 1),
            TyData::DynCallable { params, result, .. } => {
                for p in params {
                    self.check_adt_linear_args(p, span, depth + 1);
                }
                self.check_adt_linear_args(result, span, depth + 1);
            }
            TyData::Dyn {
                trait_ref,
                trait_args,
                assoc_bindings,
                ..
            }
            | TyData::BoxDyn {
                trait_ref,
                trait_args,
                assoc_bindings,
                ..
            } => {
                if let Err(msg) = self.items.check_dyn_object_safe(
                    trait_ref,
                    &trait_args,
                    &assoc_bindings,
                    self.types,
                ) && self.reported_linear_generic.insert(span)
                {
                    self.diags.push(diag::error(diag::GENERIC_BOUND, span, msg));
                }
                for a in trait_args {
                    self.check_adt_linear_args(a, span, depth + 1);
                }
                for (_, a) in assoc_bindings {
                    self.check_adt_linear_args(a, span, depth + 1);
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
            | TyData::OpaqueReturn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => {}
        }
    }

    pub(super) fn zonk(&mut self, ty: Ty, span: Span) -> Ty {
        match self.types.zonk(ty) {
            Some(t) => {
                self.check_adt_linear_args(t, span, 0);
                t
            }
            None => {
                if !self.reported_inference {
                    self.reported_inference = true;
                    self.diags.push(diag::error(
                        diag::TYPE_INFERENCE,
                        span,
                        "the type of this expression cannot be inferred",
                    ));
                }
                self.types.error()
            }
        }
    }

    pub(super) fn function(&mut self, f: &mut ThirFn) {
        if let Some(ot) = f.opaque_return_ty {
            f.opaque_return_ty = Some(self.zonk(ot, f.body.span));
        }
        for l in &mut f.locals {
            let span = l.span;
            l.ty = self.zonk(l.ty, span);
        }
        self.expr(&mut f.body);
        for c in &mut f.closures {
            let span = c.body.span;
            for t in &mut c.capture_tys {
                *t = self.zonk(*t, span);
            }
            for t in &mut c.param_tys {
                *t = self.zonk(*t, span);
            }
            c.result = self.zonk(c.result, span);
            for l in &mut c.locals {
                let lspan = l.span;
                l.ty = self.zonk(l.ty, lspan);
            }
            self.expr(&mut c.body);
        }
        if !expr_contains_suspend(&f.body) {
            let mut reported: std::collections::HashSet<LocalId> = std::collections::HashSet::new();
            if self.explicit_direct {
                for (li, l) in f.locals.iter().enumerate() {
                    let lid = LocalId(li as u32);
                    if self.may_suspend_on_drop(l.ty, &f.closures)
                        && !local_is_consumed(&f.body, lid)
                    {
                        reported.insert(lid);
                        self.diags.push(diag::error(
                            diag::GENERIC_BOUND,
                            l.span,
                            "default Drop cleanup may suspend and lacks a Closed fact or a Suspend execution root",
                        ));
                    }
                }
            }
            let mut tainted: std::collections::HashSet<LocalId> = std::collections::HashSet::new();
            for &p in &f.params {
                if self.ty_owns_task_or_async_reg(f.locals[p.0 as usize].ty, 0) {
                    tainted.insert(p);
                }
            }
            if !tainted.is_empty() {
                loop {
                    let before = tainted.len();
                    propagate_tainted_locals(&f.body, &mut tainted, |lid| {
                        self.may_suspend_on_drop(f.locals[lid.0 as usize].ty, &f.closures)
                    });
                    if tainted.len() == before {
                        break;
                    }
                }
                for (li, l) in f.locals.iter().enumerate() {
                    let lid = LocalId(li as u32);
                    if tainted.contains(&lid)
                        && !reported.contains(&lid)
                        && !local_is_consumed(&f.body, lid)
                        && !local_is_poll_closed(&f.body, lid)
                        && !local_is_called(&f.body, lid)
                    {
                        self.diags.push(diag::error(
                            diag::GENERIC_BOUND,
                            l.span,
                            "default Drop cleanup may suspend and lacks a Closed fact or a Suspend execution root",
                        ));
                    }
                }
            }
        }
    }

    pub(super) fn ty_owns_task_or_async_reg(&self, ty: Ty, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        match self.data(ty) {
            TyData::Tuple(xs) | TyData::Union { members: xs, .. } => xs
                .iter()
                .any(|&x| self.ty_owns_task_or_async_reg(x, depth + 1)),
            TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
                self.ty_owns_task_or_async_reg(element, depth + 1)
            }
            TyData::ErrorUnion { ok, err } => {
                self.ty_owns_task_or_async_reg(ok, depth + 1)
                    || self.ty_owns_task_or_async_reg(err, depth + 1)
            }
            TyData::Adt { adt, args, .. } => {
                let decl = self.items.adt(adt);
                decl.variants.iter().any(|v| {
                    v.fields.iter().any(|fld| {
                        let fty = if let TyData::Param(idx) = self.data(fld.ty) {
                            args.get(idx as usize).copied().unwrap_or(fld.ty)
                        } else {
                            fld.ty
                        };
                        self.ty_owns_task_or_async_reg(fty, depth + 1)
                    })
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Never
            | TyData::Param(_)
            | TyData::Var(_)
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Opaque(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::Error => false,
        }
    }

    pub(super) fn may_suspend_on_drop(&self, ty: Ty, closures: &[ThirClosure]) -> bool {
        match self.data(ty) {
            TyData::Closure { id, .. } => {
                if let Some(clo) = closures.get(id.0 as usize) {
                    clo.capture_tys
                        .iter()
                        .any(|&cty| self.may_suspend_on_drop(cty, closures))
                } else {
                    true
                }
            }
            TyData::ImplCallable { .. } | TyData::OpaqueReturn { .. } => true,
            TyData::Tuple(_)
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::ErrorUnion { .. }
            | TyData::Union { .. }
            | TyData::Adt { .. } => self.ty_owns_task_or_async_reg(ty, 0),
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Never
            | TyData::Param(_)
            | TyData::Var(_)
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::FnPtr { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Opaque(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::Error => false,
        }
    }

    pub(super) fn data(&self, ty: Ty) -> TyData {
        self.types.data(ty).clone()
    }

    pub(super) fn is_copy(&mut self, ty: Ty) -> bool {
        self.items.is_copy_in_env(ty, self.generics, self.types)
    }

    #[cold]
    #[inline(never)]
    fn report_copy_bound_error(&mut self, arg: Ty, param_name: &str, span: Span) {
        let arg_str = crate::ty_fmt::format_ty(self.items, self.types, arg, self.generics);
        self.diags.push(
            diag::error(
                diag::GENERIC_BOUND,
                span,
                format!("type argument `{arg_str}` for `{param_name}` must be `Copy`"),
            )
            .with_note(
                "types with `Drop`, linear obligations, or mutable references are not `Copy`",
            ),
        );
    }

    #[cold]
    #[inline(never)]
    fn report_linear_bound_error(&mut self, arg: Ty, param_name: &str, span: Span) {
        let arg_str = crate::ty_fmt::format_ty(self.items, self.types, arg, self.generics);
        self.diags.push(
            diag::error(
                diag::GENERIC_BOUND,
                span,
                format!(
                    "linear type argument `{arg_str}` for `{param_name}` requires a `?Linear` bound"
                ),
            )
            .with_note(format!(
                "add `{param_name}: ?Linear` on the generic declaration if linear values are supported"
            )),
        );
    }

    #[cold]
    #[inline(never)]
    fn report_send_share_bound_error(
        &mut self,
        arg: Ty,
        param_name: &str,
        span: Span,
        bound_name: &'static str,
        note: &'static str,
    ) {
        let arg_str = crate::ty_fmt::format_ty(self.items, self.types, arg, self.generics);
        self.diags.push(
            diag::error(
                diag::GENERIC_BOUND,
                span,
                format!("type argument `{arg_str}` for `{param_name}` must satisfy `{bound_name}`"),
            )
            .with_note(note),
        );
    }

    #[cold]
    #[inline(never)]
    fn report_callable_bound_error(
        &mut self,
        arg: Ty,
        param_name: &str,
        want_k: ClosureKind,
        span: Span,
    ) {
        let arg_str = crate::ty_fmt::format_ty(self.items, self.types, arg, self.generics);
        let label = match want_k {
            ClosureKind::Fn => "Fn^",
            ClosureKind::FnMut => "Fn~",
            ClosureKind::FnOnce => "Fn",
        };
        self.diags.push(
            diag::error(
                diag::GENERIC_BOUND,
                span,
                format!(
                    "type argument `{arg_str}` for `{param_name}` does not satisfy `{label}` callable bound"
                ),
            )
            .with_note("callable hierarchy is `Fn^` (shared) <: `Fn~` (mut) <: `Fn` (once)"),
        );
    }

    #[cold]
    #[inline(never)]
    fn report_trait_bound_error(
        &mut self,
        arg: Ty,
        param_name: &str,
        trait_ref: crate::ty::TraitRef,
        span: Span,
    ) {
        let arg_str = crate::ty_fmt::format_ty(self.items, self.types, arg, self.generics);
        let tr_decl = self.items.trait_decl(trait_ref);
        let tname = tr_decl.name.clone();
        let tr_span = tr_decl.span;
        let mut d = diag::error(
            diag::GENERIC_BOUND,
            span,
            format!("type argument `{arg_str}` for `{param_name}` does not satisfy `{tname}`"),
        );
        d.relate(
            zil_base::DiagnosticRole::DefinedHere,
            Some(tr_span),
            None,
            format!("trait `{tname}` declared here"),
        );
        self.diags.push(d);
    }

    pub(super) fn check_generic_bounds(
        &mut self,
        generics: &[crate::items::GenericInfo],
        type_args: &[Ty],
        subst_args: &[Ty],
        span: Span,
    ) {
        self.check_generic_bounds_with_scopes(generics, type_args, subst_args, &[], span);
    }

    pub(super) fn check_generic_bounds_with_scopes(
        &mut self,
        generics: &[crate::items::GenericInfo],
        type_args: &[Ty],
        subst_args: &[Ty],
        scope_addrs: &[crate::ty::ScopeAddrSpec],
        span: Span,
    ) {
        for (g, a) in generics.iter().zip(type_args.iter()) {
            if g.copy && !self.is_copy(*a) {
                self.report_copy_bound_error(*a, &g.name, span);
            }
            if !g.maybe_linear && self.items.is_linear(*a, self.generics, self.types) {
                self.report_linear_bound_error(*a, &g.name, span);
            }
            if g.send && !self.items.is_send(*a, self.generics, self.types) {
                self.report_send_share_bound_error(
                    *a,
                    &g.name,
                    span,
                    "Send",
                    "value cannot safely cross task or thread boundaries",
                );
            }
            if g.share && !self.items.is_share(*a, self.generics, self.types) {
                self.report_send_share_bound_error(
                    *a,
                    &g.name,
                    span,
                    "Share",
                    "value cannot be safely shared across concurrent tasks",
                );
            }
            if let Some((want_k, wp, wr)) = &g.callable
                && !self.items.satisfies_callable_bound_with_scopes(
                    *a,
                    *want_k,
                    wp,
                    *wr,
                    subst_args,
                    scope_addrs,
                    self.generics,
                    self.types,
                )
            {
                self.report_callable_bound_error(*a, &g.name, *want_k, span);
            }
            for bound in &g.traits {
                let inst_bound = crate::items::TraitBound {
                    trait_ref: bound.trait_ref,
                    trait_args: bound
                        .trait_args
                        .iter()
                        .map(|t| {
                            let s = self.types.subst(*t, subst_args);
                            self.items.normalize_ty_in_env(s, self.generics, self.types)
                        })
                        .collect(),
                    assoc_bindings: bound
                        .assoc_bindings
                        .iter()
                        .map(|(n, t)| {
                            let s = self.types.subst(*t, subst_args);
                            (
                                n.clone(),
                                self.items.normalize_ty_in_env(s, self.generics, self.types),
                            )
                        })
                        .collect(),
                };
                if !self
                    .items
                    .satisfies_trait_bound(*a, &inst_bound, self.generics, self.types)
                {
                    self.report_trait_bound_error(*a, &g.name, bound.trait_ref, span);
                }
            }
        }
    }

    pub(super) fn pat(&mut self, p: &mut Pat) {
        p.ty = self.zonk(p.ty, p.span);
        match &mut p.kind {
            PatKind::Wild | PatKind::Binding(_) | PatKind::RefBinding { .. } => {}
            PatKind::Deref(inner) => self.pat(inner),
            PatKind::Lit(l) => {
                let (l, ty, span) = (*l, p.ty, p.span);
                self.literal(l, ty, span);
            }
            PatKind::Tuple(items) => items.iter_mut().for_each(|i| self.pat(i)),
            PatKind::Adt { args, fields, .. } => {
                for a in args.iter_mut() {
                    *a = self.zonk(*a, p.span);
                }
                fields.iter_mut().for_each(|f| self.pat(f));
            }
            PatKind::ErrorArm { inner, .. } => self.pat(inner),
            PatKind::UnionArm { member_ty, inner } => {
                *member_ty = self.zonk(*member_ty, p.span);
                self.pat(inner);
            }
        }
    }

    pub(super) fn literal(&mut self, l: Lit, ty: Ty, span: Span) {
        match (l, self.data(ty)) {
            (Lit::Int(v), TyData::Int(t)) => {
                if !literal::int_fits(v, t, self.layout.pointer_bits()) {
                    self.diags.push(diag::error(
                        diag::LITERAL_RANGE,
                        span,
                        format!("literal {v} does not fit its type"),
                    ));
                }
            }
            (Lit::Float(fl), TyData::Float(zil_ir::body::FloatTy::F32)) => {
                if fl.f32_bits.is_none() {
                    self.diags.push(diag::error(
                        diag::LITERAL_RANGE,
                        span,
                        "float literal does not fit f32",
                    ));
                }
            }
            (Lit::Float(fl), TyData::Float(zil_ir::body::FloatTy::F64)) => {
                if fl.f64_bits.is_none() {
                    self.diags.push(diag::error(
                        diag::LITERAL_RANGE,
                        span,
                        "float literal does not fit f64",
                    ));
                }
            }
            (Lit::Bool(_), TyData::Bool)
            | (Lit::Unit, TyData::Unit)
            | (Lit::Int(_), TyData::Type)
            | (_, TyData::Error) => {}
            _ => self.diags.push(diag::error(
                diag::TYPE_MISMATCH,
                span,
                "the literal does not have the expected type",
            )),
        }
    }

    /// The operand domain of a binary operator (`body::rvalue_ty` is the
    /// structural counterpart; this one reports source diagnostics).
    pub(super) fn binary_domain(&mut self, op: BinOp, operand: Ty, span: Span) {
        let kind = self.data(operand);
        let ok = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                matches!(kind, TyData::Int(_) | TyData::Float(_))
            }
            BinOp::WrappingAdd
            | BinOp::WrappingSub
            | BinOp::WrappingMul
            | BinOp::Shl
            | BinOp::Shr => {
                matches!(kind, TyData::Int(_))
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                matches!(kind, TyData::Int(_) | TyData::Bool)
            }
            BinOp::Eq | BinOp::Ne => matches!(
                kind,
                TyData::Int(_)
                    | TyData::Float(_)
                    | TyData::Bool
                    | TyData::Unit
                    | TyData::Type
                    | TyData::RawPtr { .. }
                    | TyData::ScopePtr { .. }
                    | TyData::Opaque(OpaqueKind::ForeignHandle | OpaqueKind::PoolKey(_))
            ),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                matches!(kind, TyData::Int(_) | TyData::Float(_))
            }
        } || matches!(kind, TyData::Error);
        if !ok {
            self.operator_error(span, "the operator does not apply to this type");
        }
    }

    pub(super) fn type_min_align(&mut self, ty: Ty, depth: usize) -> u32 {
        if depth > 16 {
            return 1;
        }
        let ptr_align = self.layout.pointer_abi_align;
        let i64_align = self.layout.i64_align;
        match self.data(ty) {
            TyData::Adt { adt, args, .. } => {
                let decl = self.items.adt(adt);
                let mut a = decl.min_align.unwrap_or(1);
                let raw_fields: Vec<Ty> = decl
                    .variants
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect();
                for fty in raw_fields {
                    let ft = self.types.subst(fty, &args);
                    a = a.max(self.type_min_align(ft, depth + 1));
                }
                a
            }
            TyData::Tuple(items) => items
                .into_iter()
                .map(|t| self.type_min_align(t, depth + 1))
                .max()
                .unwrap_or(1),
            TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
                self.type_min_align(element, depth + 1)
            }
            TyData::Int(i) => match i {
                IntTy::I8 | IntTy::U8 => 1,
                IntTy::I16 | IntTy::U16 => 2,
                IntTy::I32 | IntTy::U32 => 4,
                IntTy::I64 | IntTy::U64 => i64_align,
                IntTy::Isize | IntTy::Usize => ptr_align,
            },
            TyData::Float(FloatTy::F32) => 4,
            TyData::Float(FloatTy::F64) => 8,
            TyData::Ref { pointee, .. } => {
                if matches!(
                    self.types.data(self.types.shallow(pointee)),
                    TyData::Slice(_)
                ) {
                    ptr_align.max(i64_align)
                } else {
                    ptr_align
                }
            }
            TyData::RawPtr { .. }
            | TyData::FnPtr { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. } => ptr_align,
            TyData::Opaque(op) => match op {
                OpaqueKind::Vec(_) | OpaqueKind::VecIntoIter(_) => ptr_align.max(i64_align),
                OpaqueKind::SyncCell(_) | OpaqueKind::PoolKey(_) => i64_align,
                OpaqueKind::Cell(inner) => self.type_min_align(inner, depth + 1),
                OpaqueKind::Mutex(_)
                | OpaqueKind::MutexGuard(_)
                | OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::Pool(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskGroup
                | OpaqueKind::AsyncTaskReservation { .. } => ptr_align,
            },
            TyData::ScopePtr { addr, pointee, .. } => {
                if matches!(
                    self.types.data(self.types.shallow(pointee)),
                    TyData::Dyn { .. } | TyData::DynCallable { .. }
                ) {
                    ptr_align
                } else {
                    match self.types.zonk_scope_addr(addr) {
                        ScopeAddrSpec::Concrete(ScopeAddr::U16) => 2,
                        ScopeAddrSpec::Concrete(ScopeAddr::U32) => 4,
                        ScopeAddrSpec::Concrete(ScopeAddr::Native)
                        | ScopeAddrSpec::Param(_)
                        | ScopeAddrSpec::Var(_) => ptr_align,
                    }
                }
            }
            TyData::ErrorUnion { ok, err } => self
                .type_min_align(ok, depth + 1)
                .max(self.type_min_align(err, depth + 1)),
            TyData::Union { members, .. } => members
                .into_iter()
                .map(|t| self.type_min_align(t, depth + 1))
                .max()
                .unwrap_or(1),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Type
            | TyData::Slice(_)
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Var(_)
            | TyData::Error => 1,
        }
    }

    pub(super) fn check_compact_align(&mut self, val_ty: Ty, addr: ScopeAddrSpec, span: Span) {
        let base_align = match addr {
            ScopeAddrSpec::Concrete(ScopeAddr::U16) => Some(64u32),
            ScopeAddrSpec::Concrete(ScopeAddr::U32) => Some(4096u32),
            ScopeAddrSpec::Concrete(ScopeAddr::Native)
            | ScopeAddrSpec::Param(_)
            | ScopeAddrSpec::Var(_) => None,
        };
        if let Some(limit) = base_align {
            let need = self.type_min_align(val_ty, 0);
            if need > limit {
                self.diags.push(diag::error(
                    "E-COMPACT-ALIGN",
                    span,
                    format!(
                        "type alignment ({need} bytes) exceeds compact scope base alignment ({limit} bytes)"
                    ),
                ));
            }
        }
    }

    pub(super) fn operator_error(&mut self, span: Span, message: &str) {
        self.diags
            .push(diag::error(diag::OPERATOR_TYPE, span, message.to_string()));
    }

    pub(super) fn expr(&mut self, e: &mut Expr) {
        e.ty = self.zonk(e.ty, e.span);
        let span = e.span;
        let ty = e.ty;
        match &mut e.kind {
            ExprKind::Lit(l) => {
                let l = *l;
                self.literal(l, ty, span);
            }
            ExprKind::StaticUtf(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
            ExprKind::ScopeArenaNew { addr } => {
                *addr = self.types.zonk_scope_addr(*addr);
            }
            ExprKind::ScopeDeref { ptr, addr, .. } => {
                *addr = self.types.zonk_scope_addr(*addr);
                self.expr(ptr);
            }
            ExprKind::ScopePlace { addr, value, .. }
            | ExprKind::ScopeTryPlace { addr, value, .. } => {
                *addr = self.types.zonk_scope_addr(*addr);
                self.expr(value);
                self.check_compact_align(value.ty, *addr, span);
                if self.items.is_linear(value.ty, self.generics, self.types) {
                    self.diags.push(diag::error(
                        diag::RESOURCE_TYPE,
                        span,
                        "linear values cannot be placed into a scope with `@`",
                    ));
                }
            }
            ExprKind::ScopeMerge { addr, body, .. } => {
                *addr = self.types.zonk_scope_addr(*addr);
                self.expr(body);
            }
            ExprKind::ForClose {
                args,
                scope_addrs,
                body,
                ..
            } => {
                for a in args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                for sa in scope_addrs.iter_mut() {
                    *sa = self.types.zonk_scope_addr(*sa);
                }
                self.expr(body);
            }
            ExprKind::CellNew { value } => {
                self.expr(value);
            }
            ExprKind::CellGet { cell } => {
                self.expr(cell);
                if !self.is_copy(ty) {
                    self.diags.push(diag::error(
                        diag::GENERIC_BOUND,
                        span,
                        "`Cell.get` requires a `Copy` element type",
                    ));
                }
            }
            ExprKind::CellSet { cell, value } => {
                self.expr(cell);
                self.expr(value);
                if self.items.is_linear(value.ty, self.generics, self.types) {
                    self.diags.push(diag::error(
                        diag::RESOURCE_TYPE,
                        span,
                        "`Cell.set` cannot overwrite a linear value; use `Cell.replace`",
                    ));
                }
            }
            ExprKind::CellReplace { cell, value } => {
                self.expr(cell);
                self.expr(value);
            }
            ExprKind::PoolPut { pool, value } => {
                self.expr(pool);
                self.expr(value);
            }
            ExprKind::PoolGet { pool, key, .. } | ExprKind::PoolRemove { pool, key } => {
                self.expr(pool);
                self.expr(key);
            }
            ExprKind::PoolLen { pool } => {
                self.expr(pool);
            }
            ExprKind::FnRef { func, type_args } => {
                for a in type_args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                let generics = self.items.func(*func).generics.clone();
                self.check_generic_bounds(&generics, type_args, type_args, span);
            }
            ExprKind::Field { base, args, .. } => {
                self.expr(base);
                for a in args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
            }
            ExprKind::TupleField { base, .. } => self.expr(base),
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                self.expr(place);
                if let Some(st) = start {
                    self.expr(st);
                }
                if let Some(en) = end {
                    self.expr(en);
                }
            }
            ExprKind::UnsizeDyn { expr, concrete_ty } => {
                self.expr(expr);
                *concrete_ty = self.zonk(*concrete_ty, span);
            }
            ExprKind::Deref(inner)
            | ExprKind::Borrow { place: inner, .. }
            | ExprKind::AddrOf { place: inner, .. }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner)
            | ExprKind::Len(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::Try(inner)
            | ExprKind::CtEval(inner) => self.expr(inner),
            ExprKind::PtrAdd { ptr, count } => {
                self.expr(ptr);
                self.expr(count);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
                let is_int = matches!(self.data(index.ty), TyData::Int(_) | TyData::Error);
                if !is_int {
                    self.operator_error(index.span, "an index must be an integer");
                }
            }
            ExprKind::Unary { op, operand } => {
                self.expr(operand);
                let ok = match (*op, self.data(operand.ty)) {
                    (UnOp::Not, TyData::Bool | TyData::Int(_)) => true,
                    (UnOp::Neg | UnOp::WrappingNeg, TyData::Int(i)) => i.signed(),
                    (UnOp::Neg, TyData::Float(_)) => true,
                    (_, TyData::Error) => true,
                    _ => false,
                };
                if !ok {
                    self.operator_error(span, "the operator does not apply to this type");
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                self.expr(lhs);
                self.expr(rhs);
                let (op, lty) = (*op, lhs.ty);
                self.binary_domain(op, lty, span);
            }
            ExprKind::Logical { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Convert { operand } => {
                self.expr(operand);
                let numeric =
                    |d: &TyData| matches!(d, TyData::Int(_) | TyData::Float(_) | TyData::Error);
                if !numeric(&self.data(operand.ty)) || !numeric(&self.data(ty)) {
                    self.diags.push(diag::error(
                        diag::NUMERIC_CONVERSION,
                        span,
                        "conversions apply to numeric values only",
                    ));
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                scope_addrs,
                scope_args: _,
                scope_alias_unknown: _,
                task_scope_args: _,
                args,
            } => {
                for a in type_args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                for sa in scope_addrs.iter_mut() {
                    *sa = self.types.zonk_scope_addr(*sa);
                }
                let generics = self.items.func(*callee).generics.clone();
                self.check_generic_bounds_with_scopes(
                    &generics,
                    type_args,
                    type_args,
                    scope_addrs,
                    span,
                );
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::IndirectCall { callee, args } => {
                self.expr(callee);
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::Closure { captures, .. } | ExprKind::Go { captures, .. } => {
                captures.iter_mut().for_each(|c| self.expr(c));
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    self.expr(g);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                self.expr(reservation);
                captures.iter_mut().for_each(|c| self.expr(c));
            }
            ExprKind::Select { arms } => {
                for arm in arms.iter_mut() {
                    arm.captures.iter_mut().for_each(|c| self.expr(c));
                    arm.cand_ty = self.zonk(arm.cand_ty, arm.span);
                    self.pat(&mut arm.pat);
                    self.expr(&mut arm.handler);
                }
            }
            ExprKind::TaskScopeNew => {}
            ExprKind::ClosureCall { closure, args, .. } => {
                self.expr(closure);
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::TraitCall {
                trait_ref,
                trait_args,
                method_args,
                self_ty,
                method,
                args,
            } => {
                for a in trait_args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                for a in method_args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                *self_ty = self.zonk(*self_ty, span);
                if !method_args.is_empty()
                    && let Some(tm_generics) = self
                        .items
                        .trait_decl(*trait_ref)
                        .methods
                        .iter()
                        .find(|m| m.name == *method)
                        .map(|m| m.generics.clone())
                {
                    let mut full_subst = trait_args.clone();
                    full_subst.extend(method_args.iter().copied());
                    self.check_generic_bounds(&tm_generics, method_args, &full_subst, span);
                }
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::DynCall { object, args, .. } => {
                self.expr(object);
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::ForeignCall { args, .. } => {
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::Intrinsic { args, .. } => {
                args.iter_mut().for_each(|a| self.expr(a));
            }
            ExprKind::Adt { args, fields, .. } => {
                for a in args.iter_mut() {
                    *a = self.zonk(*a, span);
                }
                fields.iter_mut().for_each(|f| self.expr(f));
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => {
                items.iter_mut().for_each(|i| self.expr(i))
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.expr(cond);
                self.expr(then);
                if let Some(o) = otherwise {
                    self.expr(o);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for a in arms {
                    self.pat(&mut a.pattern);
                    if let Some(g) = &mut a.guard {
                        self.expr(g);
                    }
                    self.expr(&mut a.body);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => {
                            self.expr(init);
                            self.pat(pattern);
                        }
                        Stmt::Expr(e) | Stmt::Defer(e) => self.expr(e),
                    }
                }
            }
            ExprKind::Loop(body) | ExprKind::LabeledBlock(body) => self.expr(body),
            ExprKind::While { cond, body } => {
                self.expr(cond);
                self.expr(body);
            }
            ExprKind::Return(v) | ExprKind::Break(_, v) => {
                if let Some(v) = v {
                    self.expr(v);
                }
            }
            ExprKind::Assign { place, op, value } => {
                self.expr(place);
                self.expr(value);
                if let Some(op) = *op {
                    let ty = place.ty;
                    self.binary_domain(op, ty, span);
                }
            }
            ExprKind::Swap { left, right } => {
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Replace { place, value } => {
                self.expr(place);
                self.expr(value);
            }
        }
    }
}

pub(super) fn expr_contains_suspend(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Intrinsic {
            op:
                IntrinsicOp::YieldNow
                | IntrinsicOp::AsyncBlocking
                | IntrinsicOp::AsyncSleepUntil
                | IntrinsicOp::AsyncWaitI32
                | IntrinsicOp::AsyncWaitI64
                | IntrinsicOp::AsyncWaitTaskScope
                | IntrinsicOp::AsyncIoWait
                | IntrinsicOp::TryJoin,
            ..
        }
        | ExprKind::TaskScopeNew
        | ExprKind::TaskWait(_)
        | ExprKind::TaskCancel(_)
        | ExprKind::Select { .. } => true,
        ExprKind::Go { captures, .. } => captures.iter().any(expr_contains_suspend),
        ExprKind::TaskTryReserve { group, .. } => {
            group.as_deref().is_some_and(expr_contains_suspend)
        }
        ExprKind::TaskReserveStart {
            reservation,
            captures,
            ..
        } => expr_contains_suspend(reservation) || captures.iter().any(expr_contains_suspend),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::ClosureFnRef(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::PoolNew
        | ExprKind::Continue(_)
        | ExprKind::Trap => false,
        ExprKind::Field { base, .. }
        | ExprKind::TupleField { base, .. }
        | ExprKind::Deref(base)
        | ExprKind::ScopeDeref { ptr: base, .. }
        | ExprKind::ScopePlace { value: base, .. }
        | ExprKind::ScopeTryPlace { value: base, .. }
        | ExprKind::ScopeMerge { body: base, .. }
        | ExprKind::ForClose { body: base, .. }
        | ExprKind::PoolLen { pool: base }
        | ExprKind::CellNew { value: base }
        | ExprKind::CellGet { cell: base }
        | ExprKind::Borrow { place: base, .. }
        | ExprKind::AddrOf { place: base, .. }
        | ExprKind::PtrCast { operand: base }
        | ExprKind::UnsizeDyn { expr: base, .. }
        | ExprKind::UnsafeBlock(base)
        | ExprKind::SyncBlock(base)
        | ExprKind::SerialBlock { body: base, .. }
        | ExprKind::Unary { operand: base, .. }
        | ExprKind::Convert { operand: base }
        | ExprKind::Len(base)
        | ExprKind::ArrayRepeat(base)
        | ExprKind::Try(base)
        | ExprKind::ErrorInject { value: base, .. }
        | ExprKind::UnionInject { value: base }
        | ExprKind::CtEval(base)
        | ExprKind::LabeledBlock(base)
        | ExprKind::Loop(base) => expr_contains_suspend(base),
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            expr_contains_suspend(place)
                || start.as_deref().is_some_and(expr_contains_suspend)
                || end.as_deref().is_some_and(expr_contains_suspend)
        }
        ExprKind::Index { base, index }
        | ExprKind::PtrAdd {
            ptr: base,
            count: index,
        }
        | ExprKind::PoolPut {
            pool: base,
            value: index,
        }
        | ExprKind::PoolGet {
            pool: base,
            key: index,
            ..
        }
        | ExprKind::PoolRemove {
            pool: base,
            key: index,
        }
        | ExprKind::CellSet {
            cell: base,
            value: index,
        }
        | ExprKind::CellReplace {
            cell: base,
            value: index,
        }
        | ExprKind::Binary {
            lhs: base,
            rhs: index,
            ..
        }
        | ExprKind::Logical {
            lhs: base,
            rhs: index,
            ..
        }
        | ExprKind::Assign {
            place: base,
            value: index,
            ..
        }
        | ExprKind::Swap {
            left: base,
            right: index,
        }
        | ExprKind::Replace {
            place: base,
            value: index,
        } => expr_contains_suspend(base) || expr_contains_suspend(index),
        ExprKind::Tuple(xs)
        | ExprKind::Array(xs)
        | ExprKind::Call { args: xs, .. }
        | ExprKind::TraitCall { args: xs, .. }
        | ExprKind::ForeignCall { args: xs, .. }
        | ExprKind::Intrinsic { args: xs, .. }
        | ExprKind::Adt { fields: xs, .. }
        | ExprKind::Closure { captures: xs, .. } => xs.iter().any(expr_contains_suspend),
        ExprKind::IndirectCall { callee, args }
        | ExprKind::ClosureCall {
            closure: callee,
            args,
            ..
        }
        | ExprKind::DynCall {
            object: callee,
            args,
            ..
        } => expr_contains_suspend(callee) || args.iter().any(expr_contains_suspend),
        ExprKind::Return(v) | ExprKind::Break(_, v) => {
            v.as_deref().is_some_and(expr_contains_suspend)
        }
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            expr_contains_suspend(cond)
                || expr_contains_suspend(then)
                || otherwise.as_deref().is_some_and(expr_contains_suspend)
        }
        ExprKind::While { cond, body } => {
            expr_contains_suspend(cond) || expr_contains_suspend(body)
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_contains_suspend(scrutinee)
                || arms.iter().any(|a| {
                    a.guard.as_deref().is_some_and(expr_contains_suspend)
                        || expr_contains_suspend(&a.body)
                })
        }
        ExprKind::Block(stmts) => stmts.iter().any(|s| match s {
            Stmt::Let { init, .. } => expr_contains_suspend(init),
            Stmt::Expr(x) | Stmt::Defer(x) => expr_contains_suspend(x),
        }),
    }
}

pub(super) fn unwrap_local_ref(e: &Expr) -> Option<LocalId> {
    match &e.kind {
        ExprKind::Local(l) => Some(*l),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Capture(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::Borrow { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::UnsizeDyn { .. }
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
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Call { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::Closure { .. }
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
        | ExprKind::Trap
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. } => None,
    }
}

pub(super) fn local_is_consumed(e: &Expr, root: LocalId) -> bool {
    value_is_consumed(e, Some(root), None)
}

pub(super) fn unwrap_local_or_borrow_ref(e: &Expr) -> Option<LocalId> {
    match &e.kind {
        ExprKind::Local(l) => Some(*l),
        ExprKind::Borrow { place: inner, .. } => unwrap_local_or_borrow_ref(inner),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Capture(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::UnsizeDyn { .. }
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
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Call { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::Closure { .. }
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
        | ExprKind::Trap
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. } => None,
    }
}

pub(super) fn collect_pat_bindings(pat: &Pat, out: &mut Vec<LocalId>) {
    match &pat.kind {
        PatKind::Binding(l) => out.push(*l),
        PatKind::Tuple(ps) => {
            for p in ps {
                collect_pat_bindings(p, out);
            }
        }
        PatKind::Adt { fields, .. } => {
            for p in fields {
                collect_pat_bindings(p, out);
            }
        }
        PatKind::ErrorArm { inner, .. }
        | PatKind::UnionArm { inner, .. }
        | PatKind::Deref(inner) => collect_pat_bindings(inner, out),
        PatKind::Wild | PatKind::RefBinding { .. } | PatKind::Lit(_) => {}
    }
}

pub(super) fn expr_any(e: &Expr, pred: &mut impl FnMut(&Expr) -> bool) -> bool {
    if pred(e) {
        return true;
    }
    match &e.kind {
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::ClosureFnRef(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::TaskScopeNew
        | ExprKind::PoolNew
        | ExprKind::Continue(_)
        | ExprKind::Trap => false,
        ExprKind::Go { captures, .. } => captures.iter().any(|c| expr_any(c, pred)),
        ExprKind::TaskTryReserve { group, .. } => {
            group.as_deref().is_some_and(|g| expr_any(g, pred))
        }
        ExprKind::TaskReserveStart {
            reservation,
            captures,
            ..
        } => expr_any(reservation, pred) || captures.iter().any(|c| expr_any(c, pred)),
        ExprKind::Select { arms } => arms
            .iter()
            .any(|a| a.captures.iter().any(|c| expr_any(c, pred)) || expr_any(&a.handler, pred)),
        ExprKind::Field { base, .. }
        | ExprKind::TupleField { base, .. }
        | ExprKind::Deref(base)
        | ExprKind::ScopeDeref { ptr: base, .. }
        | ExprKind::ScopePlace { value: base, .. }
        | ExprKind::ScopeTryPlace { value: base, .. }
        | ExprKind::ScopeMerge { body: base, .. }
        | ExprKind::ForClose { body: base, .. }
        | ExprKind::PoolLen { pool: base }
        | ExprKind::CellNew { value: base }
        | ExprKind::CellGet { cell: base }
        | ExprKind::Borrow { place: base, .. }
        | ExprKind::AddrOf { place: base, .. }
        | ExprKind::PtrCast { operand: base }
        | ExprKind::UnsizeDyn { expr: base, .. }
        | ExprKind::UnsafeBlock(base)
        | ExprKind::SyncBlock(base)
        | ExprKind::SerialBlock { body: base, .. }
        | ExprKind::TaskWait(base)
        | ExprKind::TaskCancel(base)
        | ExprKind::Unary { operand: base, .. }
        | ExprKind::Convert { operand: base }
        | ExprKind::Len(base)
        | ExprKind::ArrayRepeat(base)
        | ExprKind::Try(base)
        | ExprKind::ErrorInject { value: base, .. }
        | ExprKind::UnionInject { value: base }
        | ExprKind::CtEval(base)
        | ExprKind::LabeledBlock(base)
        | ExprKind::Loop(base) => expr_any(base, pred),
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            expr_any(place, pred)
                || start.as_deref().is_some_and(|x| expr_any(x, pred))
                || end.as_deref().is_some_and(|x| expr_any(x, pred))
        }
        ExprKind::Index { base, index }
        | ExprKind::PtrAdd {
            ptr: base,
            count: index,
        }
        | ExprKind::PoolPut {
            pool: base,
            value: index,
        }
        | ExprKind::PoolGet {
            pool: base,
            key: index,
            ..
        }
        | ExprKind::PoolRemove {
            pool: base,
            key: index,
        }
        | ExprKind::CellSet {
            cell: base,
            value: index,
        }
        | ExprKind::CellReplace {
            cell: base,
            value: index,
        }
        | ExprKind::Binary {
            lhs: base,
            rhs: index,
            ..
        }
        | ExprKind::Logical {
            lhs: base,
            rhs: index,
            ..
        }
        | ExprKind::While {
            cond: base,
            body: index,
        }
        | ExprKind::Assign {
            place: base,
            value: index,
            ..
        }
        | ExprKind::Swap {
            left: base,
            right: index,
        }
        | ExprKind::Replace {
            place: base,
            value: index,
        } => expr_any(base, pred) || expr_any(index, pred),
        ExprKind::Return(v) | ExprKind::Break(_, v) => {
            v.as_deref().is_some_and(|x| expr_any(x, pred))
        }
        ExprKind::Adt { fields, .. }
        | ExprKind::Tuple(fields)
        | ExprKind::Array(fields)
        | ExprKind::Closure {
            captures: fields, ..
        }
        | ExprKind::Call { args: fields, .. }
        | ExprKind::ForeignCall { args: fields, .. }
        | ExprKind::Intrinsic { args: fields, .. }
        | ExprKind::TraitCall { args: fields, .. } => fields.iter().any(|x| expr_any(x, pred)),
        ExprKind::IndirectCall { callee, args }
        | ExprKind::ClosureCall {
            closure: callee,
            args,
            ..
        }
        | ExprKind::DynCall {
            object: callee,
            args,
            ..
        } => expr_any(callee, pred) || args.iter().any(|x| expr_any(x, pred)),
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            expr_any(cond, pred)
                || expr_any(then, pred)
                || otherwise.as_deref().is_some_and(|x| expr_any(x, pred))
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_any(scrutinee, pred)
                || arms.iter().any(|a| {
                    a.guard.as_deref().is_some_and(|g| expr_any(g, pred)) || expr_any(&a.body, pred)
                })
        }
        ExprKind::Block(stmts) => stmts.iter().any(|s| match s {
            Stmt::Let { init, .. } => expr_any(init, pred),
            Stmt::Expr(x) | Stmt::Defer(x) => expr_any(x, pred),
        }),
    }
}

pub(super) fn expr_mentions_any(e: &Expr, set: &std::collections::HashSet<LocalId>) -> bool {
    expr_any(
        e,
        &mut |sub| matches!(sub.kind, ExprKind::Local(l) if set.contains(&l)),
    )
}

pub(super) fn propagate_tainted_locals(
    e: &Expr,
    tainted: &mut std::collections::HashSet<LocalId>,
    mut may_suspend: impl FnMut(LocalId) -> bool,
) {
    pub(super) fn walk(
        e: &Expr,
        tainted: &mut std::collections::HashSet<LocalId>,
        may_suspend: &mut impl FnMut(LocalId) -> bool,
    ) {
        match &e.kind {
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => {
                            walk(init, tainted, may_suspend);
                            if expr_mentions_any(init, tainted) {
                                let mut bound = Vec::new();
                                collect_pat_bindings(pattern, &mut bound);
                                for b in bound {
                                    if may_suspend(b) {
                                        tainted.insert(b);
                                    }
                                }
                            }
                        }
                        Stmt::Expr(x) | Stmt::Defer(x) => walk(x, tainted, may_suspend),
                    }
                }
            }
            ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. } => walk(inner, tainted, may_suspend),
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                walk(value, tainted, may_suspend);
                if let Some(dst) = unwrap_local_ref(place)
                    && expr_mentions_any(value, tainted)
                    && may_suspend(dst)
                {
                    tainted.insert(dst);
                }
            }
            ExprKind::Swap { left, right } => {
                if let (Some(l), Some(r)) = (unwrap_local_ref(left), unwrap_local_ref(right)) {
                    let lt = tainted.contains(&l);
                    let rt = tainted.contains(&r);
                    if rt && may_suspend(l) {
                        tainted.insert(l);
                    }
                    if lt && may_suspend(r) {
                        tainted.insert(r);
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                walk(scrutinee, tainted, may_suspend);
                let scrut_tainted = expr_mentions_any(scrutinee, tainted);
                for arm in arms {
                    if scrut_tainted {
                        let mut bound = Vec::new();
                        collect_pat_bindings(&arm.pattern, &mut bound);
                        for b in bound {
                            if may_suspend(b) {
                                tainted.insert(b);
                            }
                        }
                    }
                    walk(&arm.body, tainted, may_suspend);
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                walk(cond, tainted, may_suspend);
                walk(then, tainted, may_suspend);
                if let Some(eb) = otherwise {
                    walk(eb, tainted, may_suspend);
                }
            }
            ExprKind::Loop(body) | ExprKind::LabeledBlock(body) => walk(body, tainted, may_suspend),
            ExprKind::While { cond, body } => {
                walk(cond, tainted, may_suspend);
                walk(body, tainted, may_suspend);
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    walk(&arm.handler, tainted, may_suspend);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
            | ExprKind::PoolNew
            | ExprKind::PoolPut { .. }
            | ExprKind::PoolGet { .. }
            | ExprKind::PoolRemove { .. }
            | ExprKind::PoolLen { .. }
            | ExprKind::CellNew { .. }
            | ExprKind::CellGet { .. }
            | ExprKind::CellSet { .. }
            | ExprKind::CellReplace { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
            | ExprKind::PtrAdd { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Call { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::Closure { .. }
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
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_) => {}
            ExprKind::Break(_, opt) => {
                if let Some(v) = opt {
                    walk(v, tainted, may_suspend);
                }
            }
        }
    }
    walk(e, tainted, &mut may_suspend);
}

pub(super) fn local_is_poll_closed(_e: &Expr, _target: LocalId) -> bool {
    false
}

pub(super) fn local_is_called(e: &Expr, target: LocalId) -> bool {
    expr_any(e, &mut |sub| match &sub.kind {
        ExprKind::ClosureCall {
            closure: callee, ..
        }
        | ExprKind::IndirectCall { callee, .. } => {
            unwrap_local_or_borrow_ref(callee) == Some(target)
        }
        ExprKind::TraitCall { args, .. } => {
            args.first().and_then(unwrap_local_or_borrow_ref) == Some(target)
        }
        ExprKind::DynCall { object, .. } => unwrap_local_or_borrow_ref(object) == Some(target),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::Borrow { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::UnsizeDyn { .. }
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
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Call { .. }
        | ExprKind::Closure { .. }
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
        | ExprKind::Trap
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. } => false,
    })
}

pub(super) fn unwrap_capture_ref(e: &Expr) -> Option<u32> {
    match &e.kind {
        ExprKind::Capture(c) => Some(*c),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::Borrow { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::UnsizeDyn { .. }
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
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Call { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::Closure { .. }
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
        | ExprKind::Trap
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. } => None,
    }
}

pub(super) fn pat_binds_local(pat: &Pat, target: LocalId) -> bool {
    match &pat.kind {
        PatKind::Binding(l) | PatKind::RefBinding { local: l, .. } => *l == target,
        PatKind::Deref(inner)
        | PatKind::ErrorArm { inner, .. }
        | PatKind::UnionArm { inner, .. } => pat_binds_local(inner, target),
        PatKind::Tuple(ps) | PatKind::Adt { fields: ps, .. } => {
            ps.iter().any(|p| pat_binds_local(p, target))
        }
        PatKind::Wild | PatKind::Lit(_) => false,
    }
}

pub(super) fn expr_declares_local(e: &Expr, target: LocalId) -> bool {
    match &e.kind {
        ExprKind::Block(stmts) => stmts.iter().any(|s| match s {
            Stmt::Let { pattern, init } => {
                pat_binds_local(pattern, target) || expr_declares_local(init, target)
            }
            Stmt::Expr(x) | Stmt::Defer(x) => expr_declares_local(x, target),
        }),
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            expr_declares_local(cond, target)
                || expr_declares_local(then, target)
                || otherwise
                    .as_deref()
                    .is_some_and(|x| expr_declares_local(x, target))
        }
        ExprKind::While { cond, body } => {
            expr_declares_local(cond, target) || expr_declares_local(body, target)
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_declares_local(scrutinee, target)
                || arms.iter().any(|a| {
                    pat_binds_local(&a.pattern, target)
                        || a.guard
                            .as_deref()
                            .is_some_and(|g| expr_declares_local(g, target))
                        || expr_declares_local(&a.body, target)
                })
        }
        ExprKind::Select { arms } => arms.iter().any(|a| {
            a.captures.iter().any(|c| expr_declares_local(c, target))
                || pat_binds_local(&a.pat, target)
                || expr_declares_local(&a.handler, target)
        }),
        ExprKind::Go { captures, .. } => captures.iter().any(|c| expr_declares_local(c, target)),
        ExprKind::TaskTryReserve { group, .. } => group
            .as_deref()
            .is_some_and(|g| expr_declares_local(g, target)),
        ExprKind::TaskReserveStart {
            reservation,
            captures,
            ..
        } => {
            expr_declares_local(reservation, target)
                || captures.iter().any(|c| expr_declares_local(c, target))
        }
        ExprKind::TaskScopeNew => false,
        ExprKind::Loop(inner)
        | ExprKind::LabeledBlock(inner)
        | ExprKind::ScopeMerge { body: inner, .. }
        | ExprKind::ForClose { body: inner, .. }
        | ExprKind::UnsafeBlock(inner)
        | ExprKind::SyncBlock(inner)
        | ExprKind::SerialBlock { body: inner, .. }
        | ExprKind::TaskWait(inner)
        | ExprKind::TaskCancel(inner)
        | ExprKind::CtEval(inner)
        | ExprKind::Try(inner)
        | ExprKind::Deref(inner)
        | ExprKind::ScopeDeref { ptr: inner, .. }
        | ExprKind::PoolLen { pool: inner }
        | ExprKind::CellGet { cell: inner }
        | ExprKind::CellNew { value: inner }
        | ExprKind::ScopePlace { value: inner, .. }
        | ExprKind::ScopeTryPlace { value: inner, .. }
        | ExprKind::ErrorInject { value: inner, .. }
        | ExprKind::UnionInject { value: inner }
        | ExprKind::Len(inner)
        | ExprKind::ArrayRepeat(inner)
        | ExprKind::Unary { operand: inner, .. }
        | ExprKind::Convert { operand: inner }
        | ExprKind::PtrCast { operand: inner }
        | ExprKind::UnsizeDyn { expr: inner, .. }
        | ExprKind::Field { base: inner, .. }
        | ExprKind::TupleField { base: inner, .. }
        | ExprKind::Return(Some(inner))
        | ExprKind::Break(_, Some(inner)) => expr_declares_local(inner, target),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Logical { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | ExprKind::PtrAdd {
            ptr: lhs,
            count: rhs,
        }
        | ExprKind::Assign {
            place: lhs,
            value: rhs,
            ..
        }
        | ExprKind::Swap {
            left: lhs,
            right: rhs,
        }
        | ExprKind::Replace {
            place: lhs,
            value: rhs,
        }
        | ExprKind::PoolPut {
            pool: lhs,
            value: rhs,
        }
        | ExprKind::PoolGet {
            pool: lhs,
            key: rhs,
            ..
        }
        | ExprKind::PoolRemove {
            pool: lhs,
            key: rhs,
        }
        | ExprKind::CellSet {
            cell: lhs,
            value: rhs,
        }
        | ExprKind::CellReplace {
            cell: lhs,
            value: rhs,
        } => expr_declares_local(lhs, target) || expr_declares_local(rhs, target),
        ExprKind::Call { args, .. }
        | ExprKind::TraitCall { args, .. }
        | ExprKind::ForeignCall { args, .. }
        | ExprKind::Intrinsic { args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::Array(args)
        | ExprKind::Adt { fields: args, .. }
        | ExprKind::Closure { captures: args, .. } => {
            args.iter().any(|a| expr_declares_local(a, target))
        }
        ExprKind::ClosureCall { closure, args, .. }
        | ExprKind::IndirectCall {
            callee: closure,
            args,
        }
        | ExprKind::DynCall {
            object: closure,
            args,
            ..
        } => {
            expr_declares_local(closure, target)
                || args.iter().any(|a| expr_declares_local(a, target))
        }
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            expr_declares_local(place, target)
                || start
                    .as_deref()
                    .is_some_and(|s| expr_declares_local(s, target))
                || end
                    .as_deref()
                    .is_some_and(|s| expr_declares_local(s, target))
        }
        ExprKind::Borrow { place, .. } | ExprKind::AddrOf { place, .. } => {
            expr_declares_local(place, target)
        }
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::ClosureFnRef(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::PoolNew
        | ExprKind::Break(_, None)
        | ExprKind::Continue(_)
        | ExprKind::Trap
        | ExprKind::Return(None) => false,
    }
}

pub(super) fn value_is_consumed(
    e: &Expr,
    root_local: Option<LocalId>,
    root_cap: Option<u32>,
) -> bool {
    pub(super) fn walk(
        e: &Expr,
        aliases: &mut Vec<LocalId>,
        root_local: Option<LocalId>,
        root_cap: Option<u32>,
    ) -> bool {
        let is_alias = |x: &Expr, aliases: &[LocalId]| {
            unwrap_local_ref(x).is_some_and(|l| aliases.contains(&l))
                || (root_cap.is_some() && unwrap_capture_ref(x) == root_cap)
        };
        match &e.kind {
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => {
                            if is_alias(init, aliases) {
                                if let PatKind::Binding(local) = pattern.kind {
                                    aliases.push(local);
                                }
                            } else if walk(init, aliases, root_local, root_cap) {
                                return true;
                            }
                        }
                        Stmt::Expr(x) | Stmt::Defer(x) => {
                            if walk(x, aliases, root_local, root_cap) {
                                return true;
                            }
                            if matches!(x.kind, ExprKind::Return(_)) {
                                return false;
                            }
                        }
                    }
                }
                false
            }
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                if *mode == ClosureCallMode::Once && is_alias(closure, aliases) {
                    return true;
                }
                if args.iter().any(|a| is_alias(a, aliases)) {
                    return true;
                }
                walk(closure, aliases, root_local, root_cap)
                    || args.iter().any(|a| walk(a, aliases, root_local, root_cap))
            }
            ExprKind::Call { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Closure { captures: args, .. } => {
                args.iter().any(|a| is_alias(a, aliases))
                    || args.iter().any(|a| walk(a, aliases, root_local, root_cap))
            }
            ExprKind::IndirectCall { callee, args }
            | ExprKind::DynCall {
                object: callee,
                args,
                ..
            } => {
                args.iter().any(|a| is_alias(a, aliases))
                    || walk(callee, aliases, root_local, root_cap)
                    || args.iter().any(|a| walk(a, aliases, root_local, root_cap))
            }
            ExprKind::Return(Some(v)) | ExprKind::Break(_, Some(v)) => {
                is_alias(v, aliases) || walk(v, aliases, root_local, root_cap)
            }
            ExprKind::Return(None) | ExprKind::Break(_, None) => false,
            ExprKind::ErrorInject { value, .. }
            | ExprKind::UnionInject { value }
            | ExprKind::ScopePlace { value, .. }
            | ExprKind::ScopeTryPlace { value, .. }
            | ExprKind::CellNew { value } => {
                is_alias(value, aliases) || walk(value, aliases, root_local, root_cap)
            }
            ExprKind::PoolPut { pool, value }
            | ExprKind::CellSet { cell: pool, value }
            | ExprKind::CellReplace { cell: pool, value } => {
                is_alias(value, aliases)
                    || walk(pool, aliases, root_local, root_cap)
                    || walk(value, aliases, root_local, root_cap)
            }
            ExprKind::Borrow { .. } | ExprKind::AddrOf { .. } | ExprKind::SliceBorrow { .. } => {
                false
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                if let Some(l) = root_local {
                    if expr_declares_local(then, l) {
                        return walk(then, &mut aliases.clone(), root_local, root_cap);
                    }
                    if otherwise
                        .as_deref()
                        .is_some_and(|x| expr_declares_local(x, l))
                    {
                        return otherwise
                            .as_deref()
                            .is_some_and(|x| walk(x, &mut aliases.clone(), root_local, root_cap));
                    }
                }
                walk(cond, aliases, root_local, root_cap)
                    || (walk(then, &mut aliases.clone(), root_local, root_cap)
                        && otherwise
                            .as_deref()
                            .is_some_and(|x| walk(x, &mut aliases.clone(), root_local, root_cap)))
            }
            ExprKind::While { cond, body } => {
                if let Some(l) = root_local
                    && expr_declares_local(body, l)
                {
                    return walk(body, &mut aliases.clone(), root_local, root_cap);
                }
                walk(cond, aliases, root_local, root_cap)
            }
            ExprKind::Match { scrutinee, arms } => {
                if let Some(l) = root_local
                    && let Some(arm) = arms
                        .iter()
                        .find(|a| pat_binds_local(&a.pattern, l) || expr_declares_local(&a.body, l))
                {
                    return walk(&arm.body, &mut aliases.clone(), root_local, root_cap);
                }
                walk(scrutinee, aliases, root_local, root_cap)
                    || (!arms.is_empty()
                        && arms
                            .iter()
                            .all(|a| walk(&a.body, &mut aliases.clone(), root_local, root_cap)))
            }
            ExprKind::Select { arms } => {
                if let Some(l) = root_local
                    && let Some(arm) = arms
                        .iter()
                        .find(|a| pat_binds_local(&a.pat, l) || expr_declares_local(&a.handler, l))
                {
                    return walk(&arm.handler, &mut aliases.clone(), root_local, root_cap);
                }
                arms.iter().any(|a| {
                    a.captures
                        .iter()
                        .any(|c| walk(c, aliases, root_local, root_cap))
                }) || (!arms.is_empty()
                    && arms
                        .iter()
                        .all(|a| walk(&a.handler, &mut aliases.clone(), root_local, root_cap)))
            }
            ExprKind::Go { captures, .. } => captures
                .iter()
                .any(|c| walk(c, aliases, root_local, root_cap)),
            ExprKind::TaskTryReserve { group, .. } => group
                .as_deref()
                .is_some_and(|g| walk(g, aliases, root_local, root_cap)),
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                walk(reservation, aliases, root_local, root_cap)
                    || captures
                        .iter()
                        .any(|c| walk(c, aliases, root_local, root_cap))
            }
            ExprKind::TaskScopeNew => false,
            ExprKind::Loop(inner)
            | ExprKind::LabeledBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner)
            | ExprKind::CtEval(inner)
            | ExprKind::Try(inner)
            | ExprKind::Deref(inner)
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::PoolLen { pool: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::Len(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. } => {
                walk(inner, aliases, root_local, root_cap)
            }
            ExprKind::Index { base, index }
            | ExprKind::PtrAdd {
                ptr: base,
                count: index,
            }
            | ExprKind::PoolGet {
                pool: base,
                key: index,
                ..
            }
            | ExprKind::PoolRemove {
                pool: base,
                key: index,
            }
            | ExprKind::Binary {
                lhs: base,
                rhs: index,
                ..
            }
            | ExprKind::Logical {
                lhs: base,
                rhs: index,
                ..
            } => {
                walk(base, aliases, root_local, root_cap)
                    || walk(index, aliases, root_local, root_cap)
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                is_alias(value, aliases)
                    || walk(place, aliases, root_local, root_cap)
                    || walk(value, aliases, root_local, root_cap)
            }
            ExprKind::Swap { left, right } => {
                walk(left, aliases, root_local, root_cap)
                    || walk(right, aliases, root_local, root_cap)
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::Continue(_)
            | ExprKind::Trap => false,
        }
    }
    let mut aliases: Vec<LocalId> = root_local.into_iter().collect();
    walk(e, &mut aliases, root_local, root_cap)
}

pub(crate) fn resolve_closure_for_suspend(types: &Types, mut ty: Ty) -> Option<(usize, usize)> {
    for _ in 0..4 {
        match types.data(ty) {
            TyData::Ref { pointee, .. } => ty = *pointee,
            TyData::Closure { owner, id, .. } => {
                return Some((owner.0 as usize, id.0 as usize));
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::Union { .. }
            | TyData::FnPtr { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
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
            | TyData::Error => return None,
        }
    }
    None
}

pub(crate) fn dyn_call_is_sync_only(
    items: &Items<'_>,
    types: &Types,
    object_ty: Ty,
    slot: u32,
) -> bool {
    let mut cur = types.shallow(object_ty);
    for _ in 0..4 {
        let data = types.data(cur);
        if let TyData::Ref { pointee, .. } | TyData::ScopePtr { pointee, .. } = data {
            cur = types.shallow(*pointee);
        } else if let TyData::Dyn {
            trait_ref,
            trait_args,
            assoc_bindings,
            ..
        }
        | TyData::BoxDyn {
            trait_ref,
            trait_args,
            assoc_bindings,
            ..
        } = data
        {
            let dispatchable =
                items.dyn_dispatchable_methods(*trait_ref, trait_args, assoc_bindings, types);
            return dispatchable
                .get(slot as usize)
                .and_then(|&mi| items.trait_decl(*trait_ref).methods.get(mi))
                .is_some_and(|m| m.sync_only);
        } else {
            return false;
        }
    }
    false
}

pub(super) fn expr_suspends(
    e: &Expr,
    items: &Items<'_>,
    types: &Types,
    fn_susp: &[bool],
    cl_susp: &[Vec<bool>],
) -> bool {
    expr_suspends_inner(e, items, types, fn_susp, cl_susp, true)
}

fn expr_suspends_inner(
    e: &Expr,
    items: &Items<'_>,
    types: &Types,
    fn_susp: &[bool],
    cl_susp: &[Vec<bool>],
    include_trait_impls: bool,
) -> bool {
    match &e.kind {
        ExprKind::Intrinsic { op, args } => {
            matches!(
                *op,
                IntrinsicOp::YieldNow
                    | IntrinsicOp::AsyncBlocking
                    | IntrinsicOp::AsyncSleepUntil
                    | IntrinsicOp::AsyncWaitI32
                    | IntrinsicOp::AsyncWaitI64
                    | IntrinsicOp::AsyncWaitTaskScope
                    | IntrinsicOp::AsyncIoWait
                    | IntrinsicOp::TryJoin
            ) || args.iter().any(|a| {
                expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
            })
        }
        ExprKind::TaskScopeNew
        | ExprKind::TaskWait(_)
        | ExprKind::TaskCancel(_)
        | ExprKind::Select { .. } => true,
        ExprKind::Go { captures, .. } => captures
            .iter()
            .any(|c| expr_suspends_inner(c, items, types, fn_susp, cl_susp, include_trait_impls)),
        ExprKind::TaskTryReserve { group, .. } => group.as_deref().is_some_and(|g| {
            expr_suspends_inner(g, items, types, fn_susp, cl_susp, include_trait_impls)
        }),
        ExprKind::TaskReserveStart {
            reservation,
            captures,
            ..
        } => {
            expr_suspends_inner(
                reservation,
                items,
                types,
                fn_susp,
                cl_susp,
                include_trait_impls,
            ) || captures.iter().any(|c| {
                expr_suspends_inner(c, items, types, fn_susp, cl_susp, include_trait_impls)
            })
        }
        ExprKind::Call { callee, args, .. } => {
            fn_susp.get(callee.0 as usize).copied().unwrap_or(false)
                || args.iter().any(|a| {
                    expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::TraitCall {
            trait_ref,
            method,
            args,
            ..
        } => {
            let trait_may_suspend = include_trait_impls
                && items.trait_impls.iter().any(|imp| {
                    imp.trait_ref == *trait_ref
                        && imp.methods.iter().any(|(name, fn_ref)| {
                            name == method
                                && fn_susp.get(fn_ref.0 as usize).copied().unwrap_or(false)
                        })
                });
            trait_may_suspend
                || args.iter().any(|a| {
                    expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::ClosureCall { closure, args, .. } => {
            let target_susp = match resolve_closure_for_suspend(types, closure.ty) {
                Some((o, i)) => cl_susp
                    .get(o)
                    .and_then(|v| v.get(i))
                    .copied()
                    .unwrap_or(true),
                None => false,
            };
            target_susp
                || expr_suspends_inner(closure, items, types, fn_susp, cl_susp, include_trait_impls)
                || args.iter().any(|a| {
                    expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::IndirectCall { callee, args } => {
            expr_suspends_inner(callee, items, types, fn_susp, cl_susp, include_trait_impls)
                || args.iter().any(|a| {
                    expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::DynCall { object, slot, args } => {
            !dyn_call_is_sync_only(items, types, object.ty, *slot)
                || expr_suspends_inner(object, items, types, fn_susp, cl_susp, include_trait_impls)
                || args.iter().any(|a| {
                    expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::ForeignCall { args, .. }
        | ExprKind::Adt { fields: args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::Array(args)
        | ExprKind::Closure { captures: args, .. } => args
            .iter()
            .any(|a| expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)),
        ExprKind::ForClose { close_fn, body, .. } => {
            close_fn.is_some_and(|cf| fn_susp.get(cf.0 as usize).copied().unwrap_or(false))
                || expr_suspends_inner(body, items, types, fn_susp, cl_susp, include_trait_impls)
        }
        ExprKind::Field { base: x, .. }
        | ExprKind::TupleField { base: x, .. }
        | ExprKind::Deref(x)
        | ExprKind::ScopeDeref { ptr: x, .. }
        | ExprKind::ScopePlace { value: x, .. }
        | ExprKind::ScopeTryPlace { value: x, .. }
        | ExprKind::ScopeMerge { body: x, .. }
        | ExprKind::PoolLen { pool: x }
        | ExprKind::CellNew { value: x }
        | ExprKind::CellGet { cell: x }
        | ExprKind::Borrow { place: x, .. }
        | ExprKind::AddrOf { place: x, .. }
        | ExprKind::PtrCast { operand: x }
        | ExprKind::UnsizeDyn { expr: x, .. }
        | ExprKind::UnsafeBlock(x)
        | ExprKind::SyncBlock(x)
        | ExprKind::SerialBlock { body: x, .. }
        | ExprKind::Len(x)
        | ExprKind::ArrayRepeat(x)
        | ExprKind::Unary { operand: x, .. }
        | ExprKind::Convert { operand: x }
        | ExprKind::ErrorInject { value: x, .. }
        | ExprKind::UnionInject { value: x }
        | ExprKind::Try(x)
        | ExprKind::CtEval(x)
        | ExprKind::LabeledBlock(x)
        | ExprKind::Loop(x) => {
            expr_suspends_inner(x, items, types, fn_susp, cl_susp, include_trait_impls)
        }
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            expr_suspends_inner(place, items, types, fn_susp, cl_susp, include_trait_impls)
                || start.as_deref().is_some_and(|s| {
                    expr_suspends_inner(s, items, types, fn_susp, cl_susp, include_trait_impls)
                })
                || end.as_deref().is_some_and(|s| {
                    expr_suspends_inner(s, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::Index { base: a, index: b }
        | ExprKind::PtrAdd { ptr: a, count: b }
        | ExprKind::PoolPut { pool: a, value: b }
        | ExprKind::PoolGet {
            pool: a, key: b, ..
        }
        | ExprKind::PoolRemove { pool: a, key: b }
        | ExprKind::CellSet { cell: a, value: b }
        | ExprKind::CellReplace { cell: a, value: b }
        | ExprKind::Binary { lhs: a, rhs: b, .. }
        | ExprKind::Logical { lhs: a, rhs: b, .. }
        | ExprKind::While { cond: a, body: b }
        | ExprKind::Assign {
            place: a, value: b, ..
        }
        | ExprKind::Swap { left: a, right: b }
        | ExprKind::Replace { place: a, value: b } => {
            expr_suspends_inner(a, items, types, fn_susp, cl_susp, include_trait_impls)
                || expr_suspends_inner(b, items, types, fn_susp, cl_susp, include_trait_impls)
        }
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            expr_suspends_inner(cond, items, types, fn_susp, cl_susp, include_trait_impls)
                || expr_suspends_inner(then, items, types, fn_susp, cl_susp, include_trait_impls)
                || otherwise.as_deref().is_some_and(|o| {
                    expr_suspends_inner(o, items, types, fn_susp, cl_susp, include_trait_impls)
                })
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_suspends_inner(
                scrutinee,
                items,
                types,
                fn_susp,
                cl_susp,
                include_trait_impls,
            ) || arms.iter().any(|arm| {
                arm.guard.as_deref().is_some_and(|g| {
                    expr_suspends_inner(g, items, types, fn_susp, cl_susp, include_trait_impls)
                }) || expr_suspends_inner(
                    &arm.body,
                    items,
                    types,
                    fn_susp,
                    cl_susp,
                    include_trait_impls,
                )
            })
        }
        ExprKind::Block(stmts) => stmts.iter().any(|s| match s {
            Stmt::Let { init, .. } => {
                expr_suspends_inner(init, items, types, fn_susp, cl_susp, include_trait_impls)
            }
            Stmt::Expr(x) | Stmt::Defer(x) => {
                expr_suspends_inner(x, items, types, fn_susp, cl_susp, include_trait_impls)
            }
        }),
        ExprKind::Return(opt) | ExprKind::Break(_, opt) => opt.as_deref().is_some_and(|x| {
            expr_suspends_inner(x, items, types, fn_susp, cl_susp, include_trait_impls)
        }),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::ClosureFnRef(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::PoolNew
        | ExprKind::Continue(_)
        | ExprKind::Trap => false,
    }
}

/// Computes unconditional suspension flags directly from type-inferred THIR
/// (covering inferred dynamic callable invocations like `handlers = Vec.new();
/// handlers.push(cb); handlers[0](1)` and `handlers.pop() match { Option.Some(f) => f(1) }`),
/// without treating generic `TraitCall` / generic `ClosureCall` as unconditionally suspending.
pub(crate) fn compute_thir_unconditional_dyn_suspend(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
) -> Vec<bool> {
    let mut fn_susp = vec![false; thir.len()];
    let mut cl_susp: Vec<Vec<bool>> = thir
        .iter()
        .map(|f| vec![false; f.as_ref().map_or(0, |t| t.closures.len())])
        .collect();

    let mut changed = true;
    while changed {
        changed = false;
        for (i, tf_opt) in thir.iter().enumerate() {
            let Some(tf) = tf_opt else { continue };
            for (ci, cl) in tf.closures.iter().enumerate() {
                if !cl_susp[i][ci]
                    && expr_suspends_inner(&cl.body, items, types, &fn_susp, &cl_susp, false)
                {
                    cl_susp[i][ci] = true;
                    changed = true;
                }
            }
            if !fn_susp[i] && expr_suspends_inner(&tf.body, items, types, &fn_susp, &cl_susp, false)
            {
                fn_susp[i] = true;
                changed = true;
            }
        }
    }
    fn_susp
}

pub(crate) fn compute_suspend_flags_with_seeds(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
    seeded_fn_susp: &[bool],
) -> (Vec<bool>, Vec<Vec<bool>>) {
    let mut fn_susp = vec![false; thir.len()];
    for (i, &seeded) in seeded_fn_susp.iter().enumerate() {
        if i < fn_susp.len() && seeded {
            fn_susp[i] = true;
        }
    }
    let mut cl_susp: Vec<Vec<bool>> = thir
        .iter()
        .map(|f| vec![false; f.as_ref().map_or(0, |t| t.closures.len())])
        .collect();

    let mut changed = true;
    while changed {
        changed = false;
        for (i, tf_opt) in thir.iter().enumerate() {
            let Some(tf) = tf_opt else { continue };
            for (ci, cl) in tf.closures.iter().enumerate() {
                if !cl_susp[i][ci] && expr_suspends(&cl.body, items, types, &fn_susp, &cl_susp) {
                    cl_susp[i][ci] = true;
                    changed = true;
                }
            }
            if !fn_susp[i] && expr_suspends(&tf.body, items, types, &fn_susp, &cl_susp) {
                fn_susp[i] = true;
                changed = true;
            }
        }
    }
    (fn_susp, cl_susp)
}

/// Computes a conservative transitive `may_suspend` summary for monomorphization
/// cancel-edge generation: generic `TraitCall` (unless declared `with sync`) and
/// generic `ClosureCall` are treated as potentially suspending so every suspending
/// instantiation gets complete `cancel` cleanup edges; non-suspending instantiations
/// have dead cancel edges pruned immediately after monomorphization.
pub(crate) fn compute_may_suspend_for_cancel_with_seeds(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
    seeded_fn_susp: &[bool],
    reused_fns: Option<&[bool]>,
) -> (Vec<bool>, Vec<Vec<bool>>) {
    fn expr_may_susp(
        e: &Expr,
        items: &Items<'_>,
        types: &Types,
        fn_susp: &[bool],
        cl_susp: &[Vec<bool>],
    ) -> bool {
        match &e.kind {
            ExprKind::TraitCall {
                trait_ref,
                method,
                args,
                ..
            } => {
                let is_sync = items
                    .trait_decl(*trait_ref)
                    .methods
                    .iter()
                    .any(|m| m.name == *method && m.sync_only);
                !is_sync
                    || args
                        .iter()
                        .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::ClosureCall { closure, args, .. } => {
                let target_susp = match resolve_closure_for_suspend(types, closure.ty) {
                    Some((o, i)) => cl_susp
                        .get(o)
                        .and_then(|v| v.get(i))
                        .copied()
                        .unwrap_or(true),
                    None => true,
                };
                target_susp
                    || expr_may_susp(closure, items, types, fn_susp, cl_susp)
                    || args
                        .iter()
                        .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::Call { callee, args, .. } => {
                fn_susp.get(callee.0 as usize).copied().unwrap_or(false)
                    || args
                        .iter()
                        .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::ForClose { close_fn, body, .. } => {
                close_fn.is_some_and(|cf| fn_susp.get(cf.0 as usize).copied().unwrap_or(false))
                    || expr_may_susp(body, items, types, fn_susp, cl_susp)
            }
            ExprKind::Intrinsic { op, args } => {
                matches!(
                    *op,
                    IntrinsicOp::YieldNow
                        | IntrinsicOp::AsyncBlocking
                        | IntrinsicOp::AsyncSleepUntil
                        | IntrinsicOp::AsyncWaitI32
                        | IntrinsicOp::AsyncWaitI64
                        | IntrinsicOp::AsyncWaitTaskScope
                        | IntrinsicOp::AsyncIoWait
                        | IntrinsicOp::TryJoin
                ) || args
                    .iter()
                    .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::TaskScopeNew
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::Select { .. } => true,
            ExprKind::Go { captures, .. } => captures
                .iter()
                .any(|c| expr_may_susp(c, items, types, fn_susp, cl_susp)),
            ExprKind::TaskTryReserve { group, .. } => group
                .as_deref()
                .is_some_and(|g| expr_may_susp(g, items, types, fn_susp, cl_susp)),
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                expr_may_susp(reservation, items, types, fn_susp, cl_susp)
                    || captures
                        .iter()
                        .any(|c| expr_may_susp(c, items, types, fn_susp, cl_susp))
            }
            ExprKind::IndirectCall { callee, args } => {
                expr_may_susp(callee, items, types, fn_susp, cl_susp)
                    || args
                        .iter()
                        .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::DynCall { object, slot, args } => {
                !dyn_call_is_sync_only(items, types, object.ty, *slot)
                    || expr_may_susp(object, items, types, fn_susp, cl_susp)
                    || args
                        .iter()
                        .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp))
            }
            ExprKind::ForeignCall { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. } => args
                .iter()
                .any(|a| expr_may_susp(a, items, types, fn_susp, cl_susp)),
            ExprKind::Field { base: x, .. }
            | ExprKind::TupleField { base: x, .. }
            | ExprKind::Deref(x)
            | ExprKind::ScopeDeref { ptr: x, .. }
            | ExprKind::ScopePlace { value: x, .. }
            | ExprKind::ScopeTryPlace { value: x, .. }
            | ExprKind::ScopeMerge { body: x, .. }
            | ExprKind::PoolLen { pool: x }
            | ExprKind::CellNew { value: x }
            | ExprKind::CellGet { cell: x }
            | ExprKind::Borrow { place: x, .. }
            | ExprKind::AddrOf { place: x, .. }
            | ExprKind::PtrCast { operand: x }
            | ExprKind::UnsizeDyn { expr: x, .. }
            | ExprKind::UnsafeBlock(x)
            | ExprKind::SyncBlock(x)
            | ExprKind::SerialBlock { body: x, .. }
            | ExprKind::Len(x)
            | ExprKind::ArrayRepeat(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Convert { operand: x }
            | ExprKind::ErrorInject { value: x, .. }
            | ExprKind::UnionInject { value: x }
            | ExprKind::Try(x)
            | ExprKind::CtEval(x)
            | ExprKind::LabeledBlock(x)
            | ExprKind::Loop(x) => expr_may_susp(x, items, types, fn_susp, cl_susp),
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                expr_may_susp(place, items, types, fn_susp, cl_susp)
                    || start
                        .as_deref()
                        .is_some_and(|s| expr_may_susp(s, items, types, fn_susp, cl_susp))
                    || end
                        .as_deref()
                        .is_some_and(|s| expr_may_susp(s, items, types, fn_susp, cl_susp))
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::PoolPut { pool: a, value: b }
            | ExprKind::PoolGet {
                pool: a, key: b, ..
            }
            | ExprKind::PoolRemove { pool: a, key: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::While { cond: a, body: b }
            | ExprKind::Assign {
                place: a, value: b, ..
            }
            | ExprKind::Swap { left: a, right: b }
            | ExprKind::Replace { place: a, value: b } => {
                expr_may_susp(a, items, types, fn_susp, cl_susp)
                    || expr_may_susp(b, items, types, fn_susp, cl_susp)
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                expr_may_susp(cond, items, types, fn_susp, cl_susp)
                    || expr_may_susp(then, items, types, fn_susp, cl_susp)
                    || otherwise
                        .as_deref()
                        .is_some_and(|o| expr_may_susp(o, items, types, fn_susp, cl_susp))
            }
            ExprKind::Match { scrutinee, arms } => {
                expr_may_susp(scrutinee, items, types, fn_susp, cl_susp)
                    || arms.iter().any(|arm| {
                        arm.guard
                            .as_deref()
                            .is_some_and(|g| expr_may_susp(g, items, types, fn_susp, cl_susp))
                            || expr_may_susp(&arm.body, items, types, fn_susp, cl_susp)
                    })
            }
            ExprKind::Block(stmts) => stmts.iter().any(|s| match s {
                Stmt::Let { init, .. } => expr_may_susp(init, items, types, fn_susp, cl_susp),
                Stmt::Expr(x) | Stmt::Defer(x) => expr_may_susp(x, items, types, fn_susp, cl_susp),
            }),
            ExprKind::Return(opt) | ExprKind::Break(_, opt) => opt
                .as_deref()
                .is_some_and(|x| expr_may_susp(x, items, types, fn_susp, cl_susp)),
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::Continue(_)
            | ExprKind::Trap => false,
        }
    }

    let mut fn_susp = vec![false; thir.len()];
    for (i, &seeded) in seeded_fn_susp.iter().enumerate() {
        if i < fn_susp.len() && seeded {
            fn_susp[i] = true;
        }
    }
    if let Some(reused) = reused_fns {
        for (i, tf_opt) in thir.iter().enumerate() {
            if tf_opt.is_none() && !reused.get(i).copied().unwrap_or(false) {
                fn_susp[i] = true;
            }
        }
    }
    let mut cl_susp: Vec<Vec<bool>> = thir
        .iter()
        .map(|f| vec![false; f.as_ref().map_or(0, |t| t.closures.len())])
        .collect();

    let mut changed = true;
    while changed {
        changed = false;
        for (i, tf_opt) in thir.iter().enumerate() {
            let Some(tf) = tf_opt else { continue };
            for (ci, cl) in tf.closures.iter().enumerate() {
                if !cl_susp[i][ci] && expr_may_susp(&cl.body, items, types, &fn_susp, &cl_susp) {
                    cl_susp[i][ci] = true;
                    changed = true;
                }
            }
            if !fn_susp[i] && expr_may_susp(&tf.body, items, types, &fn_susp, &cl_susp) {
                fn_susp[i] = true;
                changed = true;
            }
        }
    }
    (fn_susp, cl_susp)
}

/// Computes a transitive fixed-point `can_suspend` summary over all THIR
/// functions and closures, then rejects any `defer` block that directly or
/// transitively invokes a suspending function/closure or an unknown indirect
/// callable.
pub fn check_defer_suspend_effects(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
    diags: &mut Vec<Diagnostic>,
) {
    check_defer_suspend_effects_with_seeds(items, types, thir, &[], diags);
}

pub(crate) fn check_defer_suspend_effects_with_seeds(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
    seeded_fn_susp: &[bool],
    diags: &mut Vec<Diagnostic>,
) {
    #[cold]
    #[inline(never)]
    fn push_defer_diag(
        diags: &mut Vec<Diagnostic>,
        span: Span,
        msg: String,
        note: &'static str,
        susp_label: &'static str,
        defined_here: Option<(Span, String)>,
    ) {
        let mut d = diag::error(diag::LOOP_CONTROL, span, msg).with_note(note);
        d.relate(
            zil_base::DiagnosticRole::SuspensionPoint,
            Some(span),
            None,
            susp_label,
        );
        if let Some((def_span, def_msg)) = defined_here {
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(def_span),
                None,
                def_msg,
            );
        }
        diags.push(d);
    }

    pub(super) fn check_defer_expr(
        e: &Expr,
        items: &Items<'_>,
        types: &Types,
        fn_susp: &[bool],
        cl_susp: &[Vec<bool>],
        diags: &mut Vec<Diagnostic>,
    ) {
        match &e.kind {
            ExprKind::Call { callee, args, .. } => {
                if fn_susp.get(callee.0 as usize).copied().unwrap_or(false) {
                    let callee_decl = items.func(*callee);
                    push_defer_diag(
                        diags,
                        e.span,
                        format!(
                            "cannot call suspending function `{}` inside a `defer` block",
                            callee_decl.name
                        ),
                        "`defer` cleanup blocks must run synchronously without suspending",
                        "suspending call inside `defer`",
                        Some((
                            callee_decl.ast.span,
                            format!("callee `{}` may suspend", callee_decl.name),
                        )),
                    );
                }
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::TraitCall {
                trait_ref,
                self_ty,
                method,
                args,
                ..
            } => {
                let method_is_sync = items
                    .trait_decl(*trait_ref)
                    .methods
                    .iter()
                    .any(|m| m.name == *method && m.sync_only);
                let trait_may_suspend = if method_is_sync {
                    false
                } else if matches!(types.data(types.shallow(*self_ty)), TyData::Param(_)) {
                    true
                } else {
                    items.trait_impls.iter().any(|imp| {
                        imp.trait_ref == *trait_ref
                            && imp.methods.iter().any(|(name, fn_ref)| {
                                name == method
                                    && fn_susp.get(fn_ref.0 as usize).copied().unwrap_or(false)
                            })
                    })
                };
                if trait_may_suspend {
                    push_defer_diag(
                        diags,
                        e.span,
                        format!(
                            "cannot call suspending trait method `{method}` inside a `defer` block"
                        ),
                        "mark the trait method `with sync` or avoid calling it inside `defer`",
                        "potential suspension point inside `defer`",
                        None,
                    );
                }
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::ClosureCall { closure, args, .. } => {
                let unsafe_target = match resolve_closure_for_suspend(types, closure.ty) {
                    Some((o, i)) => cl_susp
                        .get(o)
                        .and_then(|v| v.get(i))
                        .copied()
                        .unwrap_or(true),
                    None => true,
                };
                if unsafe_target {
                    push_defer_diag(
                        diags,
                        e.span,
                        "cannot call suspending or unknown closure inside a `defer` block"
                            .to_owned(),
                        "`defer` cleanup blocks must run synchronously without suspending",
                        "closure call may suspend inside `defer`",
                        None,
                    );
                }
                check_defer_expr(closure, items, types, fn_susp, cl_susp, diags);
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                let is_sync_fn_ptr = matches!(
                    types.data(types.shallow(callee.ty)),
                    TyData::FnPtr {
                        sync_only: true,
                        ..
                    }
                );
                if !is_sync_fn_ptr {
                    push_defer_diag(
                        diags,
                        e.span,
                        "cannot perform unknown indirect call inside a `defer` block".to_owned(),
                        "use a `with sync` function pointer inside `defer`",
                        "indirect call may suspend inside `defer`",
                        None,
                    );
                }
                check_defer_expr(callee, items, types, fn_susp, cl_susp, diags);
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::DynCall { object, slot, args } => {
                if !dyn_call_is_sync_only(items, types, object.ty, *slot) {
                    push_defer_diag(
                        diags,
                        e.span,
                        "cannot call suspending dynamic trait method inside a `defer` block (`zil_async.md §3.2`)"
                            .to_owned(),
                        "mark the trait method `with sync` or move cleanup out of `defer`",
                        "dynamic dispatch call may suspend inside `defer`",
                        None,
                    );
                }
                check_defer_expr(object, items, types, fn_susp, cl_susp, diags);
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::TaskScopeNew
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::Select { .. } => {
                push_defer_diag(
                    diags,
                    e.span,
                    "cannot suspend inside a `defer` block (`zil_async.md §3.2`)".to_owned(),
                    "`defer` cleanup blocks must run synchronously without suspending",
                    "async suspension operation inside `defer`",
                    None,
                );
            }
            ExprKind::Intrinsic { op, args } => {
                if matches!(
                    *op,
                    IntrinsicOp::YieldNow
                        | IntrinsicOp::AsyncBlocking
                        | IntrinsicOp::AsyncSleepUntil
                        | IntrinsicOp::AsyncWaitI32
                        | IntrinsicOp::AsyncWaitI64
                        | IntrinsicOp::AsyncWaitTaskScope
                        | IntrinsicOp::AsyncIoWait
                        | IntrinsicOp::TryJoin
                ) {
                    push_defer_diag(
                        diags,
                        e.span,
                        "cannot suspend inside a `defer` block (`zil_async.md §3.2`)".to_owned(),
                        "`defer` cleanup blocks must run synchronously without suspending",
                        "suspending intrinsic inside `defer`",
                        None,
                    );
                }
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::ForeignCall { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    check_defer_expr(g, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                check_defer_expr(reservation, items, types, fn_susp, cl_susp, diags);
                for a in captures {
                    check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::ForClose { close_fn, body, .. } => {
                if close_fn.is_some_and(|cf| fn_susp.get(cf.0 as usize).copied().unwrap_or(false)) {
                    diags.push(diag::error(
                        diag::LOOP_CONTROL,
                        e.span,
                        "cannot run suspending iterator `close()` inside a `defer` block (`zil_async.md §8`)",
                    ));
                }
                check_defer_expr(body, items, types, fn_susp, cl_susp, diags);
            }
            ExprKind::Field { base: x, .. }
            | ExprKind::TupleField { base: x, .. }
            | ExprKind::Deref(x)
            | ExprKind::ScopeDeref { ptr: x, .. }
            | ExprKind::ScopePlace { value: x, .. }
            | ExprKind::ScopeTryPlace { value: x, .. }
            | ExprKind::ScopeMerge { body: x, .. }
            | ExprKind::PoolLen { pool: x }
            | ExprKind::CellNew { value: x }
            | ExprKind::CellGet { cell: x }
            | ExprKind::Borrow { place: x, .. }
            | ExprKind::AddrOf { place: x, .. }
            | ExprKind::PtrCast { operand: x }
            | ExprKind::UnsizeDyn { expr: x, .. }
            | ExprKind::UnsafeBlock(x)
            | ExprKind::SyncBlock(x)
            | ExprKind::SerialBlock { body: x, .. }
            | ExprKind::Len(x)
            | ExprKind::ArrayRepeat(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Convert { operand: x }
            | ExprKind::ErrorInject { value: x, .. }
            | ExprKind::UnionInject { value: x }
            | ExprKind::Try(x)
            | ExprKind::CtEval(x)
            | ExprKind::LabeledBlock(x)
            | ExprKind::Loop(x) => {
                check_defer_expr(x, items, types, fn_susp, cl_susp, diags);
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                check_defer_expr(place, items, types, fn_susp, cl_susp, diags);
                if let Some(s) = start {
                    check_defer_expr(s, items, types, fn_susp, cl_susp, diags);
                }
                if let Some(s) = end {
                    check_defer_expr(s, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::PoolPut { pool: a, value: b }
            | ExprKind::PoolGet {
                pool: a, key: b, ..
            }
            | ExprKind::PoolRemove { pool: a, key: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::While { cond: a, body: b }
            | ExprKind::Assign {
                place: a, value: b, ..
            }
            | ExprKind::Swap { left: a, right: b }
            | ExprKind::Replace { place: a, value: b } => {
                check_defer_expr(a, items, types, fn_susp, cl_susp, diags);
                check_defer_expr(b, items, types, fn_susp, cl_susp, diags);
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                check_defer_expr(cond, items, types, fn_susp, cl_susp, diags);
                check_defer_expr(then, items, types, fn_susp, cl_susp, diags);
                if let Some(o) = otherwise {
                    check_defer_expr(o, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                check_defer_expr(scrutinee, items, types, fn_susp, cl_susp, diags);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        check_defer_expr(g, items, types, fn_susp, cl_susp, diags);
                    }
                    check_defer_expr(&arm.body, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { init, .. } => {
                            check_defer_expr(init, items, types, fn_susp, cl_susp, diags);
                        }
                        Stmt::Expr(x) | Stmt::Defer(x) => {
                            check_defer_expr(x, items, types, fn_susp, cl_susp, diags);
                        }
                    }
                }
            }
            ExprKind::Return(opt) | ExprKind::Break(_, opt) => {
                if let Some(x) = opt {
                    check_defer_expr(x, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }

    pub(super) fn walk_for_defers(
        e: &Expr,
        items: &Items<'_>,
        types: &Types,
        fn_susp: &[bool],
        cl_susp: &[Vec<bool>],
        diags: &mut Vec<Diagnostic>,
    ) {
        match &e.kind {
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { init, .. } => {
                            walk_for_defers(init, items, types, fn_susp, cl_susp, diags);
                        }
                        Stmt::Expr(x) => {
                            walk_for_defers(x, items, types, fn_susp, cl_susp, diags);
                        }
                        Stmt::Defer(x) => {
                            check_defer_expr(x, items, types, fn_susp, cl_susp, diags);
                        }
                    }
                }
            }
            ExprKind::UnsafeBlock(x)
            | ExprKind::SyncBlock(x)
            | ExprKind::SerialBlock { body: x, .. }
            | ExprKind::ScopeMerge { body: x, .. }
            | ExprKind::ForClose { body: x, .. } => {
                walk_for_defers(x, items, types, fn_susp, cl_susp, diags)
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                walk_for_defers(cond, items, types, fn_susp, cl_susp, diags);
                walk_for_defers(then, items, types, fn_susp, cl_susp, diags);
                if let Some(o) = otherwise {
                    walk_for_defers(o, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                walk_for_defers(scrutinee, items, types, fn_susp, cl_susp, diags);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        walk_for_defers(g, items, types, fn_susp, cl_susp, diags);
                    }
                    walk_for_defers(&arm.body, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Loop(x) | ExprKind::LabeledBlock(x) => {
                walk_for_defers(x, items, types, fn_susp, cl_susp, diags)
            }
            ExprKind::While { cond, body } => {
                walk_for_defers(cond, items, types, fn_susp, cl_susp, diags);
                walk_for_defers(body, items, types, fn_susp, cl_susp, diags);
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    walk_for_defers(&arm.handler, items, types, fn_susp, cl_susp, diags);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
            | ExprKind::PoolNew
            | ExprKind::PoolPut { .. }
            | ExprKind::PoolGet { .. }
            | ExprKind::PoolRemove { .. }
            | ExprKind::PoolLen { .. }
            | ExprKind::CellNew { .. }
            | ExprKind::CellGet { .. }
            | ExprKind::CellSet { .. }
            | ExprKind::CellReplace { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
            | ExprKind::PtrAdd { .. }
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
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. } => {}
            ExprKind::Break(_, opt) => {
                if let Some(x) = opt {
                    walk_for_defers(x, items, types, fn_susp, cl_susp, diags);
                }
            }
        }
    }

    let (fn_susp, cl_susp) = compute_suspend_flags_with_seeds(items, types, thir, seeded_fn_susp);

    for tf in thir.iter().flatten() {
        walk_for_defers(&tf.body, items, types, &fn_susp, &cl_susp, diags);
        for cl in &tf.closures {
            walk_for_defers(&cl.body, items, types, &fn_susp, &cl_susp, diags);
        }
    }
}
