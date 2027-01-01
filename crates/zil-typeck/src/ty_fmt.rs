//! Lightweight human-readable type formatting shared by ordinary typeck
//! diagnostics and (when `feature = "ide"` is enabled) `semantic_index`.

use zil_ir::body::{ClosureKind, FloatTy, IntTy, ScopeAddr};

use crate::items::Items;
use crate::ty::{OpaqueKind, ScopeAddrSpec, Ty, TyData, Types};

fn bare_name(qualified: &str) -> &str {
    qualified
        .rsplit("::")
        .next()
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or(qualified)
}

#[inline]
pub(crate) fn resolve_best_effort(types: &Types, ty: Ty) -> Ty {
    types.shallow(ty)
}

#[cfg(feature = "ide")]
pub(crate) fn ty_contains_error(types: &Types, ty: Ty) -> bool {
    let r = resolve_best_effort(types, ty);
    matches!(types.data(r), TyData::Error)
}

/// Region/scope display names for diagnostic type formatting.
pub(crate) struct RegionFmtCtx<'a> {
    /// Human-readable scope name (without leading `@`) indexed by region parameter id.
    pub(crate) region_names: &'a [String],
}

impl<'a> RegionFmtCtx<'a> {
    pub(crate) fn name(&self, idx: u32) -> &str {
        self.region_names
            .get(idx as usize)
            .map(String::as_str)
            .unwrap_or("_")
    }
}

fn format_scope_arg(
    reg: Option<u32>,
    addr: Option<ScopeAddrSpec>,
    rcx: &RegionFmtCtx<'_>,
) -> String {
    match (reg, addr) {
        (Some(r), Some(ScopeAddrSpec::Concrete(ScopeAddr::U32))) => {
            format!("@{}:u32", rcx.name(r))
        }
        (Some(r), Some(ScopeAddrSpec::Concrete(ScopeAddr::U16))) => {
            format!("@{}:u16", rcx.name(r))
        }
        (Some(r), _) => format!("@{}", rcx.name(r)),
        (None, Some(ScopeAddrSpec::Param(r))) => format!("@{}", rcx.name(r)),
        (None, Some(ScopeAddrSpec::Concrete(ScopeAddr::U32))) => "@_:u32".to_owned(),
        (None, Some(ScopeAddrSpec::Concrete(ScopeAddr::U16))) => "@_:u16".to_owned(),
        (None, _) => "@_".to_owned(),
    }
}

#[cold]
#[inline(never)]
pub(crate) fn format_ty(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
) -> String {
    format_ty_depth(items, types, ty, generics, None, None, false, 0)
}

#[cold]
#[inline(never)]
pub(crate) fn format_ty_qualified(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
) -> String {
    format_ty_depth(items, types, ty, generics, None, None, true, 0)
}

#[cold]
#[inline(never)]
pub(crate) fn format_ty_with_regions(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
    region_ctx: &RegionFmtCtx<'_>,
) -> String {
    format_ty_depth(items, types, ty, generics, None, Some(region_ctx), false, 0)
}

#[cfg(feature = "ide")]
pub(crate) fn format_ty_with_subst(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    decl_generics: &[crate::items::GenericInfo],
    subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
) -> String {
    let resolved = resolve_best_effort(types, ty);
    if let Some((args, caller_generics)) = subst
        && let TyData::Param(idx) = *types.data(resolved)
        && let Some(&concrete) = args.get(idx as usize)
    {
        return format_ty(items, types, concrete, caller_generics);
    }
    format_ty_depth(items, types, resolved, decl_generics, subst, None, false, 0)
}

#[allow(clippy::too_many_arguments)]
fn format_ty_depth(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
    subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
    region_ctx: Option<&RegionFmtCtx<'_>>,
    qualified: bool,
    depth: usize,
) -> String {
    if depth > 24 {
        return "...".to_owned();
    }
    let resolved = resolve_best_effort(types, ty);
    let d = depth + 1;
    let fmt = |t: Ty| format_ty_depth(items, types, t, generics, subst, region_ctx, qualified, d);
    let fmt_nom = |q: &str| {
        if qualified {
            q.to_owned()
        } else {
            bare_name(q).to_owned()
        }
    };
    match types.data(resolved) {
        TyData::Unit => "()".to_owned(),
        TyData::Bool => "bool".to_owned(),
        TyData::Never => "!".to_owned(),
        TyData::Int(i) => match i {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::Isize => "isize",
            IntTy::U8 => "u8",
            IntTy::U16 => "u16",
            IntTy::U32 => "u32",
            IntTy::U64 => "u64",
            IntTy::Usize => "usize",
        }
        .to_owned(),
        TyData::Float(f) => match f {
            FloatTy::F32 => "f32",
            FloatTy::F64 => "f64",
        }
        .to_owned(),
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            let name = items
                .adt_names
                .get(adt.0 as usize)
                .map(|s| fmt_nom(s))
                .unwrap_or_else(|| "<adt>".to_owned());
            if let Some(rcx) = region_ctx {
                let decl_regions = items
                    .adts
                    .get(adt.0 as usize)
                    .map(|d| d.region_params as usize)
                    .unwrap_or(0);
                let n_scopes = decl_regions.max(regions.len()).max(scope_addrs.len());
                if n_scopes == 0 && args.is_empty() {
                    name.to_owned()
                } else {
                    let mut rendered = Vec::with_capacity(n_scopes + args.len());
                    for i in 0..n_scopes {
                        let reg = regions.get(i).copied().flatten();
                        let addr = scope_addrs
                            .get(i)
                            .copied()
                            .map(|s| types.shallow_scope_addr(s));
                        rendered.push(format_scope_arg(reg, addr, rcx));
                    }
                    rendered.extend(args.iter().map(|a| fmt(*a)));
                    format!("{name}<{}>", rendered.join(", "))
                }
            } else if args.is_empty() {
                name.to_owned()
            } else {
                let rendered: Vec<String> = args.iter().map(|a| fmt(*a)).collect();
                format!("{name}<{}>", rendered.join(", "))
            }
        }
        TyData::Tuple(elems) => {
            let rendered: Vec<String> = elems.iter().map(|e| fmt(*e)).collect();
            format!("({})", rendered.join(", "))
        }
        TyData::Union { members, .. } => {
            let rendered: Vec<String> = members.iter().map(|m| fmt(*m)).collect();
            rendered.join(" | ")
        }
        TyData::Array { element, length } => format!("[{}; {length}]", fmt(*element)),
        TyData::ArrayConst { element, length } => format!("[{}; {}]", fmt(*element), fmt(*length)),
        TyData::Slice(elem) => format!("[{}]", fmt(*elem)),
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            let sigil = if *mutable { "~" } else { "^" };
            if let (Some(rcx), Some(r)) = (region_ctx, *region) {
                format!("{}{sigil}{}", fmt(*pointee), rcx.name(r))
            } else {
                format!("{}{sigil}", fmt(*pointee))
            }
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            let resolved_addr = types.shallow_scope_addr(*addr);
            let suffix = match resolved_addr {
                ScopeAddrSpec::Concrete(ScopeAddr::Native)
                | ScopeAddrSpec::Param(_)
                | ScopeAddrSpec::Var(_) => "",
                ScopeAddrSpec::Concrete(ScopeAddr::U32) => ":u32",
                ScopeAddrSpec::Concrete(ScopeAddr::U16) => ":u16",
            };
            if let Some(rcx) = region_ctx {
                let eff_reg = (*scope).or(match resolved_addr {
                    ScopeAddrSpec::Param(r) => Some(r),
                    ScopeAddrSpec::Concrete(_) | ScopeAddrSpec::Var(_) => None,
                });
                match eff_reg {
                    Some(r) => format!("{}@{}{suffix}", fmt(*pointee), rcx.name(r)),
                    None => format!("{}@{suffix}", fmt(*pointee)),
                }
            } else {
                format!("{}@{suffix}", fmt(*pointee))
            }
        }
        TyData::RawPtr { write, pointee } => {
            let sigil = if *write { "~&" } else { "^&" };
            format!("{}{sigil}", fmt(*pointee))
        }
        TyData::ErrorUnion { ok, err } => format!("{}!{}", fmt(*ok), fmt(*err)),
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            let ps: Vec<String> = params.iter().map(|p| fmt(*p)).collect();
            let mut tail = String::new();
            if *sync_only && *requires_trust {
                tail.push_str(" with sync, trust");
            } else if *sync_only {
                tail.push_str(" with sync");
            } else if *requires_trust {
                tail.push_str(" with trust");
            }
            format!("fn({}) -> {}{tail}", ps.join(", "), fmt(*result))
        }
        TyData::Closure {
            kind,
            params,
            result,
            ..
        }
        | TyData::ImplCallable {
            kind,
            params,
            result,
            ..
        } => {
            let mode = closure_kind_sigil(*kind);
            let ps: Vec<String> = params.iter().map(|p| fmt(*p)).collect();
            format!("Fn{mode}({}) -> {}", ps.join(", "), fmt(*result))
        }
        TyData::OpaqueReturn { owner, .. } => {
            let fdecl = items.func(*owner);
            if let Some(b) = &fdecl.opaque_return_bounds
                && let Some(first) = b.traits.first()
            {
                format!("#{}", fmt_nom(&items.trait_decl(first.trait_ref).name))
            } else {
                "#impl".to_owned()
            }
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            ..
        } => {
            let tr_decl = items.trait_decl(*trait_ref);
            let name = fmt_nom(&tr_decl.name);
            if let Some(rcx) = region_ctx {
                let n_regions = tr_decl.region_params.len().max(trait_regions.len());
                if n_regions == 0 && trait_args.is_empty() {
                    format!("dyn {name}")
                } else {
                    let mut ps = Vec::with_capacity(n_regions + trait_args.len());
                    for i in 0..n_regions {
                        let r = trait_regions.get(i).copied().flatten();
                        ps.push(
                            r.map(|idx| format!("@{}", rcx.name(idx)))
                                .unwrap_or_else(|| "@_".to_owned()),
                        );
                    }
                    ps.extend(trait_args.iter().map(|a| fmt(*a)));
                    format!("dyn {name}<{}>", ps.join(", "))
                }
            } else if trait_args.is_empty() {
                format!("dyn {name}")
            } else {
                let ps: Vec<String> = trait_args.iter().map(|a| fmt(*a)).collect();
                format!("dyn {name}<{}>", ps.join(", "))
            }
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            let mode = closure_kind_sigil(*kind);
            let ps: Vec<String> = params.iter().map(|p| fmt(*p)).collect();
            format!("dyn Fn{mode}({}) -> {}", ps.join(", "), fmt(*result))
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            ..
        } => {
            let tr_decl = items.trait_decl(*trait_ref);
            let name = fmt_nom(&tr_decl.name);
            if let Some(rcx) = region_ctx {
                let n_regions = tr_decl.region_params.len().max(trait_regions.len());
                if n_regions == 0 && trait_args.is_empty() {
                    format!("Box<dyn {name}>")
                } else {
                    let mut ps = Vec::with_capacity(n_regions + trait_args.len());
                    for i in 0..n_regions {
                        let r = trait_regions.get(i).copied().flatten();
                        ps.push(
                            r.map(|idx| format!("@{}", rcx.name(idx)))
                                .unwrap_or_else(|| "@_".to_owned()),
                        );
                    }
                    ps.extend(trait_args.iter().map(|a| fmt(*a)));
                    format!("Box<dyn {name}<{}>>", ps.join(", "))
                }
            } else if trait_args.is_empty() {
                format!("Box<dyn {name}>")
            } else {
                let ps: Vec<String> = trait_args.iter().map(|a| fmt(*a)).collect();
                format!("Box<dyn {name}<{}>>", ps.join(", "))
            }
        }
        TyData::Opaque(ok) => match ok {
            OpaqueKind::Mutex(t) => format!("Mutex<{}>", fmt(*t)),
            OpaqueKind::MutexGuard(t) => format!("MutexGuard<{}>", fmt(*t)),
            OpaqueKind::ForeignHandle => "ForeignHandle".to_owned(),
            OpaqueKind::CVoid => "c_void".to_owned(),
            OpaqueKind::ForeignCallback { params, result } => {
                let ps: Vec<String> = params.iter().map(|p| fmt(*p)).collect();
                format!("extern fn({}) -> {}", ps.join(", "), fmt(*result))
            }
            OpaqueKind::SyncCell(k) => format!("{k:?}"),
            OpaqueKind::ScopeArena(addr) => {
                if let Some(rcx) = region_ctx {
                    match types.shallow_scope_addr(*addr) {
                        ScopeAddrSpec::Param(r) => format!("ScopeArena<@{}>", rcx.name(r)),
                        ScopeAddrSpec::Concrete(ScopeAddr::U32) => "ScopeArena<:u32>".to_owned(),
                        ScopeAddrSpec::Concrete(ScopeAddr::U16) => "ScopeArena<:u16>".to_owned(),
                        ScopeAddrSpec::Concrete(ScopeAddr::Native) | ScopeAddrSpec::Var(_) => {
                            "ScopeArena".to_owned()
                        }
                    }
                } else {
                    "ScopeArena".to_owned()
                }
            }
            OpaqueKind::Pool(t) => format!("Pool<{}>", fmt(*t)),
            OpaqueKind::PoolKey(region) => {
                if let Some(rcx) = region_ctx {
                    match region {
                        Some(r) => format!("Key<@{}>", rcx.name(*r)),
                        None => "Key<@_>".to_owned(),
                    }
                } else {
                    "Key".to_owned()
                }
            }
            OpaqueKind::Cell(t) => format!("Cell<{}>", fmt(*t)),
            OpaqueKind::Vec(t) => format!("Vec<{}>", fmt(*t)),
            OpaqueKind::VecIntoIter(t) => format!("VecIntoIter<{}>", fmt(*t)),
            OpaqueKind::AsyncTaskScope(region) => {
                if let (Some(rcx), Some(r)) = (region_ctx, region) {
                    format!("TaskScope<@{}>", rcx.name(*r))
                } else {
                    "TaskScope".to_owned()
                }
            }
            OpaqueKind::AsyncTask { region, result } => {
                if let Some(rcx) = region_ctx {
                    let r = region
                        .map(|idx| format!("@{}", rcx.name(idx)))
                        .unwrap_or_else(|| "@_".to_owned());
                    format!("Task<{r}, {}>", fmt(*result))
                } else {
                    format!("Task<{}>", fmt(*result))
                }
            }
            OpaqueKind::AsyncTaskGroup => "TaskGroup".to_owned(),
            OpaqueKind::AsyncTaskReservation { region, result, .. } => {
                if let Some(rcx) = region_ctx {
                    let r = region
                        .map(|idx| format!("@{}", rcx.name(idx)))
                        .unwrap_or_else(|| "@_".to_owned());
                    format!("TaskReservation<{r}, {}>", fmt(*result))
                } else {
                    format!("TaskReservation<{}>", fmt(*result))
                }
            }
        },
        TyData::Param(idx) => {
            if let Some((args, caller_generics)) = subst
                && let Some(&concrete) = args.get(*idx as usize)
            {
                return format_ty_depth(
                    items,
                    types,
                    concrete,
                    caller_generics,
                    None,
                    region_ctx,
                    qualified,
                    d,
                );
            }
            generics
                .get(*idx as usize)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| format!("T{idx}"))
        }
        TyData::SelfParam => "Self".to_owned(),
        TyData::Assoc { base, name, .. } => format!("{}.{name}", fmt(*base)),
        TyData::ConstParam(idx) => generics
            .get(*idx as usize)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| format!("N{idx}")),
        TyData::ConstU32(n) => n.to_string(),
        TyData::Type => "Type".to_owned(),
        TyData::Var(v) => match types.var_kind(*v) {
            crate::ty::VarKind::Int => "i32".to_owned(),
            crate::ty::VarKind::Float => "f64".to_owned(),
            crate::ty::VarKind::General => "<unknown>".to_owned(),
        },
        TyData::Error => "<error>".to_owned(),
    }
}

pub(crate) fn closure_kind_sigil(kind: ClosureKind) -> &'static str {
    match kind {
        ClosureKind::Fn => "^",
        ClosureKind::FnMut => "~",
        ClosureKind::FnOnce => "",
    }
}
