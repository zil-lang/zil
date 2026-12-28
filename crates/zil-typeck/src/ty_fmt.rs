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

#[cold]
#[inline(never)]
pub(crate) fn format_ty(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
) -> String {
    format_ty_depth(items, types, ty, generics, None, 0)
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
    format_ty_depth(items, types, resolved, decl_generics, subst, 0)
}

fn format_ty_depth(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
    subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
    depth: usize,
) -> String {
    if depth > 24 {
        return "...".to_owned();
    }
    let resolved = resolve_best_effort(types, ty);
    let d = depth + 1;
    let fmt = |t: Ty| format_ty_depth(items, types, t, generics, subst, d);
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
        TyData::Adt { adt, args, .. } => {
            let name = items
                .adt_names
                .get(adt.0 as usize)
                .map(|s| bare_name(s))
                .unwrap_or("<adt>");
            if args.is_empty() {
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
            mutable, pointee, ..
        } => {
            let sigil = if *mutable { "~" } else { "^" };
            format!("{}{sigil}", fmt(*pointee))
        }
        TyData::ScopePtr { pointee, addr, .. } => {
            let suffix = match addr {
                ScopeAddrSpec::Concrete(ScopeAddr::Native)
                | ScopeAddrSpec::Param(_)
                | ScopeAddrSpec::Var(_) => "",
                ScopeAddrSpec::Concrete(ScopeAddr::U32) => ":u32",
                ScopeAddrSpec::Concrete(ScopeAddr::U16) => ":u16",
            };
            format!("{}@{suffix}", fmt(*pointee))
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
                format!("#{}", bare_name(&items.trait_decl(first.trait_ref).name))
            } else {
                "#impl".to_owned()
            }
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            ..
        } => {
            let name = bare_name(&items.trait_decl(*trait_ref).name);
            if trait_args.is_empty() {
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
            ..
        } => {
            let name = bare_name(&items.trait_decl(*trait_ref).name);
            if trait_args.is_empty() {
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
            OpaqueKind::ScopeArena(_) => "ScopeArena".to_owned(),
            OpaqueKind::Pool(t) => format!("Pool<{}>", fmt(*t)),
            OpaqueKind::PoolKey(_) => "Key".to_owned(),
            OpaqueKind::Cell(t) => format!("Cell<{}>", fmt(*t)),
            OpaqueKind::Vec(t) => format!("Vec<{}>", fmt(*t)),
            OpaqueKind::VecIntoIter(t) => format!("VecIntoIter<{}>", fmt(*t)),
            OpaqueKind::AsyncTaskScope(_) => "TaskScope".to_owned(),
            OpaqueKind::AsyncTask { result, .. } => format!("Task<{}>", fmt(*result)),
            OpaqueKind::AsyncTaskGroup => "TaskGroup".to_owned(),
            OpaqueKind::AsyncTaskReservation { result, .. } => {
                format!("TaskReservation<{}>", fmt(*result))
            }
        },
        TyData::Param(idx) => {
            if let Some((args, caller_generics)) = subst
                && let Some(&concrete) = args.get(*idx as usize)
            {
                return format_ty_depth(items, types, concrete, caller_generics, None, d);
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
