//! Fine-grained per-trait / per-type coherence fingerprinting and fast AST-level
//! interprocedural body-effect summaries (`domain_borrow_deps`, `placing_scope_params`,
//! `task_scope_params`) for incremental compilation (`G10.9`).
//!
//! ## Architecture & Soundness Invariants
//! 1. **Per-trait & per-type coherence buckets (`CoherenceIndex`)**:
//!    Replaces the monolithic `global_coherence_fp` with fine-grained canonical buckets:
//!    - `trait_buckets[(mod_path, TraitName)]`: hashes ALL `impl Trait for Target`
//!      (both concrete and blanket impls!).
//!    - `type_buckets[(mod_path, TypeName)]`: hashes ALL inherent `impl Target`,
//!      concrete `impl Trait for Target`, `impl Drop for Target`, `impl Linear for Target`,
//!      and `impl !Send / !Share for Target`.
//!    - `blanket_member_buckets[member_name]`: hashes every blanket trait impl
//!      (`impl<U> Trait for U` or non-nominal target) under each method / associated-type
//!      / associated-const name of `Trait`, so implicit method calls `x.foo()` without
//!      explicitly naming `Trait` still observe blanket impls.
//!    - `global_fallback_fp`: fail-closed bucket for unresolvable targets or blanket impls
//!      of compiler-wired lang traits (`Drop`, `Linear`, `Send`, `Share`, `std.iter.Iterator`,
//!      `std.iter.Close`).
//!
//!    Each module `M` computes its reachable `(ref_traits, ref_types, ref_members)` via
//!    a fast AST scan plus BFS over referenced items (following function param/return types,
//!    struct/enum fields, type aliases, trait supertraits, and impl signatures) and hashes
//!    ONLY the buckets intersecting its reachable set.
//!
//! 2. **Fast AST-level interprocedural body effects (`ProgramBodyEffects`)**:
//!    Computes per-function `domain_borrow_deps`, `placing_scope_params`, and
//!    `task_scope_params` directly from parsed ASTs + `ModuleSuspendSummary` in `O(AST)`
//!    time (zero `infer_fn` overhead), so editing a public/private function body to hold
//!    a domain borrow across `yield_now()` (even when `may_suspend` was already `true`!)
//!    or to start placing/spawning into a scope param immediately invalidates downstream
//!    modules while pure scalar/arithmetic body edits remain cache hits.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use zil_base::{Fingerprint, FingerprintBuilder};
use zil_syntax::ast;

use crate::ModuleInput;
use crate::incremental::{hash_impl_with_effects, hash_str};
use crate::suspend_summary::{ModuleSuspendSummary, extract_type_tail};

// ---------------------------------------------------------------------------
// Canonical item keys & AST type-alias resolution
// ---------------------------------------------------------------------------

/// Canonical `(module_path, item_name)` key (`mod_path == ""` denotes builtins/primitives).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct CanonKey {
    pub(crate) mod_path: String,
    pub(crate) name: String,
}

impl CanonKey {
    fn new(mod_path: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            mod_path: mod_path.into(),
            name: name.into(),
        }
    }

    fn builtin(name: &str) -> Self {
        Self {
            mod_path: String::new(),
            name: name.to_string(),
        }
    }
}

fn is_primitive_scalar_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "char"
    )
}

fn is_builtin_type_or_trait(name: &str) -> bool {
    is_primitive_scalar_name(name)
        || matches!(
            name,
            "str"
                | "String"
                | "Vec"
                | "Pool"
                | "PoolKey"
                | "Cell"
                | "Mutex"
                | "MutexGuard"
                | "Option"
                | "Box"
                | "Task"
                | "SyncCell"
                | "Drop"
                | "Linear"
                | "Send"
                | "Share"
                | "Copy"
                | "ClosedEnvironment"
                | "ThreadCallable"
                | "Fn"
                | "Fn~"
                | "Fn^"
                | "AllocError"
                | "DynCreateError"
                | "MutexCreateError"
        )
}

fn is_lang_trait_key(key: &CanonKey) -> bool {
    (key.mod_path.is_empty()
        && matches!(
            key.name.as_str(),
            "Drop" | "Linear" | "Send" | "Share" | "Copy"
        ))
        || (key.mod_path == "std.iter" && matches!(key.name.as_str(), "Iterator" | "Close"))
}

// ---------------------------------------------------------------------------
// Fast AST-level interprocedural body effects (`domain_borrow_deps`,
// `placing_scope_params`, `task_scope_params`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum AstDomainBorrowDep {
    /// Explicit scope region param `@region` whose borrow is held live across suspension.
    DomainParam(u32),
    /// Parameter at `param_index` (borrow/generic/container/closure/dyn/ref-derived) held
    /// live across a suspension point or passed into a suspending call.
    ParamAcrossSuspend(usize),
    /// Parameter at `param_index` flowing into a non-scalar return value.
    ReturnFlow(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FnBodyEffects {
    pub(crate) domain_borrow_deps: Vec<AstDomainBorrowDep>,
    pub(crate) placing_scope_params: Vec<u32>,
    pub(crate) task_scope_params: Vec<u32>,
}

#[derive(Default)]
pub(crate) struct ProgramBodyEffects {
    by_fn_ptr: HashMap<usize, FnBodyEffects>,
}

impl ProgramBodyEffects {
    pub(crate) fn for_fn(&self, f: &ast::Function) -> Option<&FnBodyEffects> {
        self.by_fn_ptr.get(&(f as *const ast::Function as usize))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum BorrowOrigin {
    Region(u32),
    Param(usize),
}

struct AstFnEntry<'a> {
    mod_idx: usize,
    name: &'a str,
    owner: Option<&'a str>,
    f: &'a ast::Function,
    enclosing_generics: &'a [ast::GenericParam],
}

struct EffectsIndex<'a> {
    import_aliases: Vec<HashMap<&'a str, usize>>,
    fn_by_mod_name: HashMap<(usize, &'a str), Vec<usize>>,
    fn_by_short_name: HashMap<&'a str, Vec<usize>>,
    /// `(mod_idx, fn_name)` or `(mod_idx, owner, method)` returns a known primitive scalar.
    returns_primitive_scalar: HashSet<usize>,
    /// `(mod_idx, struct_name, field_name)` has a known primitive scalar type.
    scalar_fields: HashSet<(usize, &'a str, &'a str)>,
    /// Set of known scalar field names across structs (when receiver type is known).
    field_is_ref: HashSet<(usize, &'a str, &'a str)>,
}

fn type_ref_is_primitive_scalar(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            args.is_empty() && path.len() == 1 && is_primitive_scalar_name(&path[0])
        }
        ast::TypeKind::Tuple(ts) => ts.is_empty() || ts.iter().all(type_ref_is_primitive_scalar),
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => {
            type_ref_is_primitive_scalar(inner)
        }
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn type_ref_is_ref(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Ref { .. } => true,
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => type_ref_is_ref(inner),
        ast::TypeKind::Named { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn type_ref_is_scope_ptr_handle(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::ScopePtr { .. } => true,
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => {
            type_ref_is_scope_ptr_handle(inner)
        }
        ast::TypeKind::Named { .. }
        | ast::TypeKind::Ref { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn collect_scope_regions_in_type(
    ty: &ast::TypeRef,
    region_by_name: &HashMap<&str, u32>,
    out: &mut BTreeSet<u32>,
) {
    match &ty.kind {
        ast::TypeKind::ScopePtr { scope, ty: inner } => {
            if let Some(sr) = scope
                && let Some(first) = sr.path.first()
                && let Some(&ri) = region_by_name.get(first.as_str())
            {
                out.insert(ri);
            }
            collect_scope_regions_in_type(inner, region_by_name, out);
        }
        ast::TypeKind::Ref {
            source, ty: inner, ..
        } => {
            if let Some(src_ref) = source {
                collect_scope_regions_in_source(src_ref, region_by_name, out);
            }
            collect_scope_regions_in_type(inner, region_by_name, out);
        }
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            for a in args {
                match a {
                    ast::GenericArg::Scope(sr) => {
                        if let Some(first) = sr.path.first()
                            && let Some(&ri) = region_by_name.get(first.as_str())
                        {
                            out.insert(ri);
                        }
                    }
                    ast::GenericArg::Type(t) => {
                        collect_scope_regions_in_type(t, region_by_name, out);
                    }
                    ast::GenericArg::AssociatedBinding(b) => match &b.kind {
                        ast::DynBindingKind::Type { value, .. } => {
                            collect_scope_regions_in_type(value, region_by_name, out);
                        }
                        ast::DynBindingKind::Constant { ty, .. } => {
                            collect_scope_regions_in_type(ty, region_by_name, out);
                        }
                        ast::DynBindingKind::Method { .. } => {}
                    },
                    ast::GenericArg::Const(_) => {}
                }
            }
        }
        ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Optional { ty: inner }
        | ast::TypeKind::Array { element: inner, .. }
        | ast::TypeKind::ForScope { ty: inner, .. } => {
            collect_scope_regions_in_type(inner, region_by_name, out);
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            for t in ts {
                collect_scope_regions_in_type(t, region_by_name, out);
            }
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_scope_regions_in_type(ok, region_by_name, out);
            collect_scope_regions_in_type(err, region_by_name, out);
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            for p in params {
                collect_scope_regions_in_type(p, region_by_name, out);
            }
            collect_scope_regions_in_type(result, region_by_name, out);
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

fn collect_scope_regions_in_source(
    src: &ast::SourceRef,
    region_by_name: &HashMap<&str, u32>,
    out: &mut BTreeSet<u32>,
) {
    match src {
        ast::SourceRef::Path(p) => {
            if let Some(first) = p.first()
                && let Some(&ri) = region_by_name.get(first.as_str())
            {
                out.insert(ri);
            }
        }
        ast::SourceRef::Set(items) => {
            for it in items {
                collect_scope_regions_in_source(it, region_by_name, out);
            }
        }
    }
}

fn type_ref_may_carry_borrow_directly(ty: &ast::TypeRef, type_params: &[&str]) -> bool {
    if type_ref_is_primitive_scalar(ty) || type_ref_is_scope_ptr_handle(ty) {
        return false;
    }
    match &ty.kind {
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::ForScope { .. } => true,
        ast::TypeKind::Named { path, args } => {
            if path.len() == 1 && type_params.contains(&path[0].as_str()) {
                return true;
            }
            if path.len() == 1 && is_primitive_scalar_name(&path[0]) {
                return false;
            }
            if path.last().map(String::as_str) == Some("str") {
                return true;
            }
            if args.iter().any(|a| match a {
                ast::GenericArg::Type(t) => type_ref_may_carry_borrow_directly(t, type_params),
                ast::GenericArg::Scope(_) => true,
                ast::GenericArg::AssociatedBinding(b) => match &b.kind {
                    ast::DynBindingKind::Type { value, .. } => {
                        type_ref_may_carry_borrow_directly(value, type_params)
                    }
                    ast::DynBindingKind::Constant { ty, .. } => {
                        type_ref_may_carry_borrow_directly(ty, type_params)
                    }
                    ast::DynBindingKind::Method { .. } => false,
                },
                ast::GenericArg::Const(_) => false,
            }) {
                return true;
            }
            // Conservative for nominal user structs that could contain borrow/generic fields.
            true
        }
        ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Optional { ty: inner }
        | ast::TypeKind::Array { element: inner, .. } => {
            type_ref_may_carry_borrow_directly(inner, type_params)
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => ts
            .iter()
            .any(|t| type_ref_may_carry_borrow_directly(t, type_params)),
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_may_carry_borrow_directly(ok, type_params)
                || type_ref_may_carry_borrow_directly(err, type_params)
        }
        ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Wildcard => false,
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
            true
        }
    }
}

fn is_direct_suspend_call_name(name: &str) -> bool {
    matches!(
        name,
        "yield_now"
            | "blocking"
            | "async_io_wait"
            | "async_try_join"
            | "async_sleep_until"
            | "async_wait_i32"
            | "async_wait_i64"
            | "async_wait_task_scope"
    )
}

#[derive(Clone)]
struct CallSite {
    callee_indices: Vec<usize>,
    /// For each argument position, the borrow origins and scope origins passed.
    arg_borrow_origins: Vec<BTreeSet<BorrowOrigin>>,
    arg_scope_origins: Vec<BTreeSet<BorrowOrigin>>,
    arg_is_direct_scope_param: Vec<Option<u32>>,
}

struct FnEffectsAnalysis<'a, 'b> {
    mod_idx: usize,
    index: &'b EffectsIndex<'a>,
    susp_summaries: &'b [ModuleSuspendSummary],
    fns: &'b [AstFnEntry<'a>],
    region_by_name: HashMap<&'a str, u32>,
    /// Direct borrow origins held by a variable (e.g. `r: i64^`, `let r = s.count^`).
    var_borrow_origins: HashMap<&'a str, BTreeSet<BorrowOrigin>>,
    /// Scope-handle origins for a variable (e.g. `s: State@w` -> `{ Region(0) }`).
    var_scope_origins: HashMap<&'a str, BTreeSet<BorrowOrigin>>,
    /// Direct scope-param region of a variable (`s: State@w` -> `0`).
    var_scope_region: HashMap<&'a str, u32>,
    /// Variables referenced inside active `defer` blocks.
    defer_vars: HashSet<&'a str>,
    pinned: BTreeSet<BorrowOrigin>,
    returned: BTreeSet<BorrowOrigin>,
    direct_placing: BTreeSet<u32>,
    direct_task_scopes: BTreeSet<u32>,
    call_sites: Vec<CallSite>,
    has_non_scalar_return: bool,
    callee_may_suspend_any: bool,
}

impl<'a, 'b> FnEffectsAnalysis<'a, 'b> {
    fn resolve_call_targets(&self, callee: &'a ast::Expr) -> Vec<usize> {
        match &callee.kind {
            ast::ExprKind::Name(n) => self
                .index
                .fn_by_mod_name
                .get(&(self.mod_idx, n.as_str()))
                .cloned()
                .unwrap_or_default(),
            ast::ExprKind::TypeApply { callee: inner, .. } | ast::ExprKind::Group(inner) => {
                self.resolve_call_targets(inner)
            }
            ast::ExprKind::Member { object, member } => {
                let mname = match member {
                    ast::MemberName::Name(s) | ast::MemberName::Constrained { name: s, .. } => {
                        s.as_str()
                    }
                    ast::MemberName::TupleIndex(_) => return Vec::new(),
                };
                if let ast::ExprKind::Name(alias) = &object.kind
                    && let Some(&tgt_mod) =
                        self.index.import_aliases[self.mod_idx].get(alias.as_str())
                {
                    return self
                        .index
                        .fn_by_mod_name
                        .get(&(tgt_mod, mname))
                        .cloned()
                        .unwrap_or_default();
                }
                self.index
                    .fn_by_short_name
                    .get(mname)
                    .cloned()
                    .unwrap_or_default()
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::SyntaxExt { .. } => Vec::new(),
        }
    }

    fn callees_may_suspend(&self, callees: &[usize]) -> bool {
        callees.iter().any(|&ci| {
            let entry = &self.fns[ci];
            self.susp_summaries[entry.mod_idx].may_suspend(entry.f)
        })
    }

    fn callees_all_return_primitive_scalar(&self, callees: &[usize]) -> bool {
        !callees.is_empty()
            && callees
                .iter()
                .all(|&ci| self.index.returns_primitive_scalar.contains(&ci))
    }

    fn expr_suspends(&self, e: &'a ast::Expr) -> bool {
        match &e.kind {
            ast::ExprKind::Call { callee, arguments } => {
                if let ast::ExprKind::Name(n) = &callee.kind
                    && is_direct_suspend_call_name(n)
                {
                    return true;
                }
                if let ast::ExprKind::Member { object, member } = &callee.kind
                    && let ast::MemberName::Name(mname) = member
                {
                    if matches!(mname.as_str(), "wait" | "cancel" | "sleep_ms" | "sleep") {
                        return true;
                    }
                    if let ast::ExprKind::Name(v) = &object.kind
                        && self.var_borrow_origins.contains_key(v.as_str())
                    {
                        let targets = self.resolve_call_targets(callee);
                        if targets.is_empty() || self.callees_may_suspend(&targets) {
                            return true;
                        }
                    }
                }
                let targets = self.resolve_call_targets(callee);
                if self.callees_may_suspend(&targets) {
                    return true;
                }
                // Invoking a callable variable/param directly may suspend.
                if let ast::ExprKind::Name(n) = &callee.kind
                    && targets.is_empty()
                    && (self.var_borrow_origins.contains_key(n.as_str())
                        || self.var_scope_origins.contains_key(n.as_str()))
                {
                    return true;
                }
                self.expr_suspends(callee) || arguments.iter().any(|a| self.expr_suspends(&a.value))
            }
            ast::ExprKind::Pipeline { input, target } => {
                let targets = self.resolve_call_targets(target);
                if self.callees_may_suspend(&targets) {
                    return true;
                }
                if let ast::ExprKind::Name(n) = &target.kind
                    && is_direct_suspend_call_name(n)
                {
                    return true;
                }
                self.expr_suspends(input) || self.expr_suspends(target)
            }
            ast::ExprKind::Select { .. } | ast::ExprKind::SerialBlock { .. } => true,
            ast::ExprKind::SyncBlock { .. } => false,
            ast::ExprKind::Go { .. } => false,
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Not { expr: x }
            | ast::ExprKind::Neg { expr: x }
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::AddrOf { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::TypeApply { callee: x, .. } => self.expr_suspends(x),
            ast::ExprKind::OptionalChain { expr, postfix } => {
                if self.expr_suspends(expr) {
                    return true;
                }
                for step in postfix {
                    match step {
                        ast::ChainStep::Call { arguments, .. } => {
                            if arguments.iter().any(|a| self.expr_suspends(&a.value)) {
                                return true;
                            }
                            // Conservative if any method in a chain may suspend.
                            if self.callee_may_suspend_any {
                                return true;
                            }
                        }
                        ast::ChainStep::Index { index, .. } => {
                            if self.expr_suspends(index) {
                                return true;
                            }
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            if start.as_ref().is_some_and(|s| self.expr_suspends(s))
                                || end.as_ref().is_some_and(|s| self.expr_suspends(s))
                            {
                                return true;
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {}
                    }
                }
                false
            }
            ast::ExprKind::Binary { left, right, .. }
            | ast::ExprKind::Xor { left, right }
            | ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            }
            | ast::ExprKind::Index {
                object: left,
                index: right,
            } => self.expr_suspends(left) || self.expr_suspends(right),
            ast::ExprKind::Slice { object, start, end } => {
                self.expr_suspends(object)
                    || start.as_ref().is_some_and(|s| self.expr_suspends(s))
                    || end.as_ref().is_some_and(|s| self.expr_suspends(s))
            }
            ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
                es.iter().any(|x| self.expr_suspends(x))
            }
            ast::ExprKind::Record { ty, base, fields } => {
                ty.as_ref().is_some_and(|x| self.expr_suspends(x))
                    || base.as_ref().is_some_and(|x| self.expr_suspends(x))
                    || fields
                        .iter()
                        .any(|f| f.value.as_ref().is_some_and(|v| self.expr_suspends(v)))
            }
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                self.expr_suspends(condition)
                    || self.expr_suspends(then_value)
                    || self.expr_suspends(else_value)
            }
            ast::ExprKind::Match { value, arms } => {
                self.expr_suspends(value)
                    || arms.iter().any(|a| {
                        a.guard.as_ref().is_some_and(|g| self.expr_suspends(g))
                            || self.arrow_suspends(&a.body)
                    })
            }
            ast::ExprKind::Merge { body, .. }
            | ast::ExprKind::Block { block: body, .. }
            | ast::ExprKind::MetaBlock(body) => self.block_suspends(body),
            ast::ExprKind::Return(opt) => opt.as_ref().is_some_and(|x| self.expr_suspends(x)),
            ast::ExprKind::Closure { .. }
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => false,
        }
    }

    fn arrow_suspends(&self, body: &'a ast::ArrowBody) -> bool {
        match body {
            ast::ArrowBody::Expression(e) => self.expr_suspends(e),
            ast::ArrowBody::Block(b) => self.block_suspends(b),
            ast::ArrowBody::ValueBlock { block, tail, .. } => {
                self.block_suspends(block) || self.expr_suspends(tail)
            }
        }
    }

    fn block_suspends(&self, block: &'a ast::Block) -> bool {
        block.statements.iter().any(|s| self.stmt_suspends(s))
    }

    fn stmt_suspends(&self, stmt: &'a ast::Stmt) -> bool {
        match &stmt.kind {
            ast::StmtKind::Binding { value, .. } | ast::StmtKind::Expression(value) => {
                self.expr_suspends(value)
            }
            ast::StmtKind::Return(opt) => opt.as_ref().is_some_and(|x| self.expr_suspends(x)),
            ast::StmtKind::Yield(_) => true,
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Defer(_) => false,
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.cond_suspends(condition)
                    || self.block_suspends(then_body)
                    || else_body.as_ref().is_some_and(|eb| match eb {
                        ast::ElseBranch::Block(b) => self.block_suspends(b),
                        ast::ElseBranch::If(s) => self.stmt_suspends(s),
                    })
            }
            ast::StmtKind::While {
                condition, body, ..
            } => self.cond_suspends(condition) || self.block_suspends(body),
            ast::StmtKind::For { iterable, body, .. } => {
                // `for` loops may suspend in `next()` / `close()` unless body/iter is known sync,
                // but `self.callee_may_suspend_any` guards non-suspending functions cleanly.
                self.callee_may_suspend_any
                    || self.expr_suspends(iterable)
                    || self.block_suspends(body)
            }
            ast::StmtKind::Loop { body, .. } | ast::StmtKind::Unsafe(body) => {
                self.block_suspends(body)
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                self.expr_suspends(target) || self.expr_suspends(value)
            }
            ast::StmtKind::Meta(_) => false,
        }
    }

    fn cond_suspends(&self, cond: &'a ast::Condition) -> bool {
        match cond {
            ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                self.expr_suspends(e)
            }
        }
    }

    /// Collects all borrow-origins AND scope-handle origins referenced inside `e`.
    /// Used when taking an explicit borrow (`e^` / `e~`).
    fn collect_borrow_and_scope_origins(&self, e: &'a ast::Expr, out: &mut BTreeSet<BorrowOrigin>) {
        match &e.kind {
            ast::ExprKind::Name(n) => {
                if let Some(bs) = self.var_borrow_origins.get(n.as_str()) {
                    out.extend(bs.iter().copied());
                }
                if let Some(ss) = self.var_scope_origins.get(n.as_str()) {
                    out.extend(ss.iter().copied());
                }
            }
            ast::ExprKind::ReceiverMember(_) => {
                if let Some(bs) = self.var_borrow_origins.get("self") {
                    out.extend(bs.iter().copied());
                }
                if let Some(ss) = self.var_scope_origins.get("self") {
                    out.extend(ss.iter().copied());
                }
            }
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::AddrOf { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::TypeApply { callee: x, .. }
            | ast::ExprKind::OptionalChain { expr: x, .. }
            | ast::ExprKind::Index { object: x, .. }
            | ast::ExprKind::Slice { object: x, .. } => {
                self.collect_borrow_and_scope_origins(x, out);
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.collect_borrow_and_scope_origins(callee, out);
                for a in arguments {
                    self.collect_borrow_and_scope_origins(&a.value, out);
                }
            }
            ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
                for x in es {
                    self.collect_borrow_and_scope_origins(x, out);
                }
            }
            ast::ExprKind::If {
                then_value,
                else_value,
                ..
            } => {
                self.collect_borrow_and_scope_origins(then_value, out);
                self.collect_borrow_and_scope_origins(else_value, out);
            }
            ast::ExprKind::Coalesce { expr, else_expr } => {
                self.collect_borrow_and_scope_origins(expr, out);
                self.collect_borrow_and_scope_origins(else_expr, out);
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    /// Computes the borrow-origins carried by the VALUE produced by expression `e`.
    /// Crucially:
    /// - `s.count` (plain field read of a scalar field on `ScopePtr` `s`) produces EMPTY!
    /// - `s.count^` (`ExprKind::Borrow`) produces `{ Region(w) }`!
    /// - `r` (a borrow variable) produces `var_borrow_origins[r]`!
    /// - `r.*` (deref of scalar borrow) produces EMPTY if deref of a borrow!
    fn expr_value_borrow_origins(&self, e: &'a ast::Expr) -> BTreeSet<BorrowOrigin> {
        let mut out = BTreeSet::new();
        self.collect_value_borrow_origins(e, &mut out);
        out
    }

    fn collect_value_borrow_origins(&self, e: &'a ast::Expr, out: &mut BTreeSet<BorrowOrigin>) {
        match &e.kind {
            ast::ExprKind::Borrow { expr, .. } => {
                self.collect_borrow_and_scope_origins(expr, out);
            }
            ast::ExprKind::Name(n) => {
                if let Some(bs) = self.var_borrow_origins.get(n.as_str()) {
                    out.extend(bs.iter().copied());
                }
            }
            ast::ExprKind::ReceiverMember(_) => {
                if let Some(bs) = self.var_borrow_origins.get("self") {
                    out.extend(bs.iter().copied());
                }
            }
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::TypeApply { callee: x, .. } => {
                self.collect_value_borrow_origins(x, out);
            }
            ast::ExprKind::Deref { expr } => {
                // `r.*` reads the pointee value. If `r` is a ref to a primitive scalar (`i64^`),
                // the dereferenced value is a copied scalar (does not hold a borrow), whereas
                // `r` itself is STILL read here (captured by `collect_expr_reads`).
                // If `expr` itself is a nested borrow or non-scalar container, keep conservative
                // only when `expr` is NOT a plain borrow local or field borrow.
                let _ = expr;
            }
            ast::ExprKind::Member { object, member } => {
                let mname = match member {
                    ast::MemberName::Name(s) | ast::MemberName::Constrained { name: s, .. } => {
                        Some(s.as_str())
                    }
                    ast::MemberName::TupleIndex(_) => None,
                };
                // If this field is explicitly known to be a primitive scalar (e.g. `s.count: i64`),
                // reading the field copies a scalar value and does NOT produce a borrow!
                if let Some(mn) = mname
                    && !self.index.field_is_ref.iter().any(|(_, _, f)| *f == mn)
                    && self.index.scalar_fields.iter().any(|(_, _, f)| *f == mn)
                {
                    return;
                }
                self.collect_value_borrow_origins(object, out);
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                if postfix
                    .iter()
                    .any(|step| matches!(step, ast::ChainStep::Borrow { .. }))
                {
                    self.collect_borrow_and_scope_origins(expr, out);
                } else {
                    self.collect_value_borrow_origins(expr, out);
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                let targets = self.resolve_call_targets(callee);
                if self.callees_all_return_primitive_scalar(&targets) {
                    return;
                }
                if let ast::ExprKind::Member { object, .. } = &callee.kind {
                    self.collect_borrow_and_scope_origins(object, out);
                }
                for a in arguments {
                    self.collect_value_borrow_origins(&a.value, out);
                }
            }
            ast::ExprKind::Pipeline { input, target } => {
                let targets = self.resolve_call_targets(target);
                if self.callees_all_return_primitive_scalar(&targets) {
                    return;
                }
                self.collect_value_borrow_origins(input, out);
            }
            ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
                for x in es {
                    self.collect_value_borrow_origins(x, out);
                }
            }
            ast::ExprKind::Record { base, fields, .. } => {
                if let Some(b) = base {
                    self.collect_value_borrow_origins(b, out);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.collect_value_borrow_origins(v, out);
                    } else if let Some(bs) = self.var_borrow_origins.get(f.name.as_str()) {
                        out.extend(bs.iter().copied());
                    }
                }
            }
            ast::ExprKind::If {
                then_value,
                else_value,
                ..
            } => {
                self.collect_value_borrow_origins(then_value, out);
                self.collect_value_borrow_origins(else_value, out);
            }
            ast::ExprKind::Coalesce { expr, else_expr } => {
                self.collect_value_borrow_origins(expr, out);
                self.collect_value_borrow_origins(else_expr, out);
            }
            ast::ExprKind::Match { arms, .. } => {
                for arm in arms {
                    match &arm.body {
                        ast::ArrowBody::Expression(ex) => {
                            self.collect_value_borrow_origins(ex, out);
                        }
                        ast::ArrowBody::ValueBlock { tail, .. } => {
                            self.collect_value_borrow_origins(tail, out);
                        }
                        ast::ArrowBody::Block(_) => {}
                    }
                }
            }
            ast::ExprKind::Closure { body, .. } => {
                let mut captured = HashSet::new();
                collect_arrow_reads(body, &mut captured);
                for v in captured {
                    if let Some(bs) = self.var_borrow_origins.get(v) {
                        out.extend(bs.iter().copied());
                    }
                }
            }
            ast::ExprKind::Index { object, .. } | ast::ExprKind::Slice { object, .. } => {
                self.collect_value_borrow_origins(object, out);
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    /// Forward pass: populates `var_borrow_origins`, `var_scope_origins`, `defer_vars`,
    /// `direct_placing`, `direct_task_scopes`, and `call_sites`.
    fn forward_block(&mut self, block: &'a ast::Block) {
        for stmt in &block.statements {
            self.forward_stmt(stmt);
        }
    }

    fn forward_stmt(&mut self, stmt: &'a ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Binding {
                pattern, value, ty, ..
            } => {
                self.forward_expr(value);
                let mut b_origins = self.expr_value_borrow_origins(value);
                if let Some(tref) = ty
                    && type_ref_is_primitive_scalar(tref)
                {
                    b_origins.clear();
                }
                let mut s_origins = BTreeSet::new();
                if let ast::ExprKind::Name(src_var) = &value.kind
                    && let Some(ss) = self.var_scope_origins.get(src_var.as_str())
                {
                    s_origins.extend(ss.iter().copied());
                }
                self.bind_pattern_origins(pattern, &b_origins, &s_origins);
            }
            ast::StmtKind::Return(opt) => {
                if let Some(e) = opt {
                    self.forward_expr(e);
                    if self.has_non_scalar_return {
                        let bo = self.expr_value_borrow_origins(e);
                        self.returned.extend(bo);
                    }
                }
            }
            ast::StmtKind::Yield(e) | ast::StmtKind::Expression(e) => {
                self.forward_expr(e);
            }
            ast::StmtKind::Defer(b) => {
                collect_block_reads(b, &mut self.defer_vars);
                self.forward_block(b);
            }
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.forward_cond(condition);
                self.forward_block(then_body);
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => self.forward_block(b),
                        ast::ElseBranch::If(s) => self.forward_stmt(s),
                    }
                }
            }
            ast::StmtKind::While {
                condition, body, ..
            } => {
                self.forward_cond(condition);
                self.forward_block(body);
            }
            ast::StmtKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                self.forward_expr(iterable);
                let b_origins = self.expr_value_borrow_origins(iterable);
                self.bind_pattern_origins(pattern, &b_origins, &BTreeSet::new());
                self.forward_block(body);
            }
            ast::StmtKind::Loop { body, .. } | ast::StmtKind::Unsafe(body) => {
                self.forward_block(body);
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                self.forward_expr(target);
                self.forward_expr(value);
                if let ast::ExprKind::Name(v) = &target.kind {
                    let bo = self.expr_value_borrow_origins(value);
                    if !bo.is_empty() {
                        self.var_borrow_origins
                            .entry(v.as_str())
                            .or_default()
                            .extend(bo);
                    }
                }
            }
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
        }
    }

    fn forward_cond(&mut self, cond: &'a ast::Condition) {
        match cond {
            ast::Condition::Expression(e) => self.forward_expr(e),
            ast::Condition::Let { pattern, value } => {
                self.forward_expr(value);
                let bo = self.expr_value_borrow_origins(value);
                self.bind_pattern_origins(pattern, &bo, &BTreeSet::new());
            }
        }
    }

    fn bind_pattern_origins(
        &mut self,
        pat: &'a ast::Pattern,
        b_origins: &BTreeSet<BorrowOrigin>,
        s_origins: &BTreeSet<BorrowOrigin>,
    ) {
        match &pat.kind {
            ast::PatternKind::Name(n) => {
                if !b_origins.is_empty() {
                    self.var_borrow_origins
                        .entry(n.as_str())
                        .or_default()
                        .extend(b_origins.iter().copied());
                }
                if !s_origins.is_empty() {
                    self.var_scope_origins
                        .entry(n.as_str())
                        .or_default()
                        .extend(s_origins.iter().copied());
                }
            }
            ast::PatternKind::BindRef { pattern, .. } => {
                let mut combined = b_origins.clone();
                combined.extend(s_origins.iter().copied());
                self.bind_pattern_origins(pattern, &combined, s_origins);
            }
            ast::PatternKind::BindSome { pattern }
            | ast::PatternKind::Deref { pattern, .. }
            | ast::PatternKind::ErrorArm { pattern, .. } => {
                self.bind_pattern_origins(pattern, b_origins, s_origins);
            }
            ast::PatternKind::Tuple(ps) | ast::PatternKind::Constructor { arguments: ps, .. } => {
                for p in ps {
                    self.bind_pattern_origins(p, b_origins, s_origins);
                }
            }
            ast::PatternKind::RecordConstructor { fields, .. } => {
                for f in fields {
                    self.bind_pattern_origins(&f.pattern, b_origins, s_origins);
                }
            }
            ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
        }
    }

    fn record_place_scope(&mut self, scope: Option<&ast::ScopeRef>) {
        if let Some(sr) = scope
            && let Some(first) = sr.path.first()
        {
            if let Some(&ri) = self.region_by_name.get(first.as_str()) {
                self.direct_placing.insert(ri);
            } else if let Some(&ri) = self.var_scope_region.get(first.as_str()) {
                self.direct_placing.insert(ri);
            }
        }
    }

    fn forward_expr(&mut self, e: &'a ast::Expr) {
        match &e.kind {
            ast::ExprKind::Place { expr, scope } => {
                self.record_place_scope(scope.as_ref());
                self.forward_expr(expr);
            }
            ast::ExprKind::Go { scope, body } => {
                if let Some(sr) = scope
                    && let Some(first) = sr.path.first()
                    && let Some(&ri) = self.region_by_name.get(first.as_str())
                {
                    self.direct_task_scopes.insert(ri);
                }
                match body {
                    ast::GoBody::Expr(ex) => self.forward_expr(ex),
                    ast::GoBody::Block(b) => self.forward_block(b),
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                if let ast::ExprKind::Name(n) = &callee.kind
                    && n == "try_place"
                    && let Some(first_arg) = arguments.first()
                    && let ast::ExprKind::Name(tname) = &first_arg.value.kind
                {
                    if let Some(&ri) = self.region_by_name.get(tname.as_str()) {
                        self.direct_placing.insert(ri);
                    } else if let Some(&ri) = self.var_scope_region.get(tname.as_str()) {
                        self.direct_placing.insert(ri);
                    }
                }
                self.forward_expr(callee);
                for a in arguments {
                    self.forward_expr(&a.value);
                }
                let callee_indices = self.resolve_call_targets(callee);
                let mut arg_borrow_origins = Vec::new();
                let mut arg_scope_origins = Vec::new();
                let mut arg_is_direct_scope_param = Vec::new();
                // If method call `obj.m(args...)`, include `obj` at arg 0.
                let is_method = if let ast::ExprKind::Member { object, .. } = &callee.kind {
                    !matches!(
                        &object.kind,
                        ast::ExprKind::Name(alias)
                            if self.index.import_aliases[self.mod_idx].contains_key(alias.as_str())
                    )
                } else {
                    false
                };
                if is_method && let ast::ExprKind::Member { object, .. } = &callee.kind {
                    let mut bo = self.expr_value_borrow_origins(object);
                    let mut so = BTreeSet::new();
                    self.collect_borrow_and_scope_origins(object, &mut so);
                    let direct_reg = if let ast::ExprKind::Name(v) = &object.kind {
                        self.var_scope_region.get(v.as_str()).copied()
                    } else {
                        None
                    };
                    if bo.is_empty() && direct_reg.is_none() {
                        bo = self.expr_value_borrow_origins(object);
                    }
                    arg_borrow_origins.push(bo);
                    arg_scope_origins.push(so);
                    arg_is_direct_scope_param.push(direct_reg);
                }
                for a in arguments {
                    let bo = self.expr_value_borrow_origins(&a.value);
                    let mut so = BTreeSet::new();
                    self.collect_borrow_and_scope_origins(&a.value, &mut so);
                    let direct_reg = if let ast::ExprKind::Name(v) = &a.value.kind {
                        self.var_scope_region.get(v.as_str()).copied()
                    } else {
                        None
                    };
                    arg_borrow_origins.push(bo);
                    arg_scope_origins.push(so);
                    arg_is_direct_scope_param.push(direct_reg);
                }
                if self.callees_may_suspend(&callee_indices) {
                    for bo in &arg_borrow_origins {
                        self.pinned.extend(bo.iter().copied());
                    }
                }
                if !callee_indices.is_empty() {
                    self.call_sites.push(CallSite {
                        callee_indices,
                        arg_borrow_origins,
                        arg_scope_origins,
                        arg_is_direct_scope_param,
                    });
                }
            }
            ast::ExprKind::Pipeline { input, target } => {
                self.forward_expr(input);
                self.forward_expr(target);
                let callee_indices = self.resolve_call_targets(target);
                let bo = self.expr_value_borrow_origins(input);
                let mut so = BTreeSet::new();
                self.collect_borrow_and_scope_origins(input, &mut so);
                let direct_reg = if let ast::ExprKind::Name(v) = &input.kind {
                    self.var_scope_region.get(v.as_str()).copied()
                } else {
                    None
                };
                if self.callees_may_suspend(&callee_indices) {
                    self.pinned.extend(bo.iter().copied());
                }
                if !callee_indices.is_empty() {
                    self.call_sites.push(CallSite {
                        callee_indices,
                        arg_borrow_origins: vec![bo],
                        arg_scope_origins: vec![so],
                        arg_is_direct_scope_param: vec![direct_reg],
                    });
                }
            }
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Not { expr: x }
            | ast::ExprKind::Neg { expr: x }
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::AddrOf { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::TypeApply { callee: x, .. } => self.forward_expr(x),
            ast::ExprKind::OptionalChain { expr, postfix } => {
                self.forward_expr(expr);
                for step in postfix {
                    match step {
                        ast::ChainStep::Place { scope, .. } => {
                            self.record_place_scope(scope.as_ref());
                        }
                        ast::ChainStep::Index { index, .. } => self.forward_expr(index),
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.forward_expr(s);
                            }
                            if let Some(e) = end {
                                self.forward_expr(e);
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.forward_expr(&a.value);
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. } => {}
                    }
                }
            }
            ast::ExprKind::Binary { left, right, .. }
            | ast::ExprKind::Xor { left, right }
            | ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            }
            | ast::ExprKind::Index {
                object: left,
                index: right,
            } => {
                self.forward_expr(left);
                self.forward_expr(right);
            }
            ast::ExprKind::Slice { object, start, end } => {
                self.forward_expr(object);
                if let Some(s) = start {
                    self.forward_expr(s);
                }
                if let Some(e) = end {
                    self.forward_expr(e);
                }
            }
            ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
                for x in es {
                    self.forward_expr(x);
                }
            }
            ast::ExprKind::Record { ty, base, fields } => {
                if let Some(t) = ty {
                    self.forward_expr(t);
                }
                if let Some(b) = base {
                    self.forward_expr(b);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.forward_expr(v);
                    }
                }
            }
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                self.forward_expr(condition);
                self.forward_expr(then_value);
                self.forward_expr(else_value);
            }
            ast::ExprKind::Match { value, arms } => {
                self.forward_expr(value);
                let bo = self.expr_value_borrow_origins(value);
                for arm in arms {
                    self.bind_pattern_origins(&arm.pattern, &bo, &BTreeSet::new());
                    if let Some(g) = &arm.guard {
                        self.forward_expr(g);
                    }
                    self.forward_arrow(&arm.body);
                }
            }
            ast::ExprKind::Closure { body, .. } => {
                self.forward_arrow(body);
            }
            ast::ExprKind::Merge { body, .. }
            | ast::ExprKind::SyncBlock { block: body }
            | ast::ExprKind::SerialBlock { body, .. }
            | ast::ExprKind::Block { block: body, .. }
            | ast::ExprKind::MetaBlock(body) => self.forward_block(body),
            ast::ExprKind::Select { arms } => {
                for arm in arms {
                    self.forward_expr(&arm.candidate);
                    self.forward_arrow(&arm.handler);
                }
            }
            ast::ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.forward_expr(x);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    fn forward_arrow(&mut self, body: &'a ast::ArrowBody) {
        match body {
            ast::ArrowBody::Expression(e) => self.forward_expr(e),
            ast::ArrowBody::Block(b) => self.forward_block(b),
            ast::ArrowBody::ValueBlock { block, tail, .. } => {
                self.forward_block(block);
                self.forward_expr(tail);
            }
        }
    }

    fn pin_live_vars(&mut self, live: &HashSet<&'a str>) {
        for &v in live {
            if let Some(bs) = self.var_borrow_origins.get(v) {
                self.pinned.extend(bs.iter().copied());
            }
        }
        for &v in &self.defer_vars {
            if let Some(bs) = self.var_borrow_origins.get(v) {
                self.pinned.extend(bs.iter().copied());
            }
        }
    }

    /// Backward liveness walk over `block` to detect every borrow-carrying variable
    /// live across any suspension point (including loop back-edges and `defer` blocks).
    fn backward_block(&mut self, block: &'a ast::Block, live: &mut HashSet<&'a str>) {
        for stmt in block.statements.iter().rev() {
            self.backward_stmt(stmt, live);
        }
    }

    fn backward_stmt(&mut self, stmt: &'a ast::Stmt, live: &mut HashSet<&'a str>) {
        match &stmt.kind {
            ast::StmtKind::Binding { pattern, value, .. } => {
                let mut defs = HashSet::new();
                collect_pattern_defs(pattern, &mut defs);
                for d in defs {
                    live.remove(d);
                }
                if self.expr_suspends(value) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(value, live);
                collect_expr_reads(value, live);
            }
            ast::StmtKind::Return(opt) => {
                live.clear();
                live.extend(self.defer_vars.iter().copied());
                if let Some(e) = opt {
                    if self.expr_suspends(e) {
                        self.pin_live_vars(live);
                    }
                    self.backward_expr(e, live);
                    collect_expr_reads(e, live);
                }
            }
            ast::StmtKind::Yield(e) => {
                self.pin_live_vars(live);
                self.backward_expr(e, live);
                collect_expr_reads(e, live);
            }
            ast::StmtKind::Expression(e) => {
                if self.expr_suspends(e) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(e, live);
                collect_expr_reads(e, live);
            }
            ast::StmtKind::Defer(b) => {
                collect_block_reads(b, live);
            }
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                let mut live_then = live.clone();
                self.backward_block(then_body, &mut live_then);
                let mut live_else = live.clone();
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => self.backward_block(b, &mut live_else),
                        ast::ElseBranch::If(s) => self.backward_stmt(s, &mut live_else),
                    }
                }
                live.clear();
                live.extend(live_then);
                live.extend(live_else);
                self.backward_cond(condition, live);
            }
            ast::StmtKind::While {
                condition, body, ..
            } => {
                // Two-pass fixed-point over loop body for back-edge liveness.
                for _ in 0..2 {
                    let mut body_live = live.clone();
                    self.backward_block(body, &mut body_live);
                    self.backward_cond(condition, &mut body_live);
                    live.extend(body_live);
                }
            }
            ast::StmtKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                for _ in 0..2 {
                    let mut body_live = live.clone();
                    self.backward_block(body, &mut body_live);
                    let mut defs = HashSet::new();
                    collect_pattern_defs(pattern, &mut defs);
                    for d in defs {
                        body_live.remove(d);
                    }
                    if self.callee_may_suspend_any || self.expr_suspends(iterable) {
                        self.pin_live_vars(&body_live);
                    }
                    live.extend(body_live);
                }
                collect_expr_reads(iterable, live);
            }
            ast::StmtKind::Loop { body, .. } => {
                for _ in 0..2 {
                    let mut body_live = live.clone();
                    self.backward_block(body, &mut body_live);
                    live.extend(body_live);
                }
            }
            ast::StmtKind::Unsafe(body) => {
                self.backward_block(body, live);
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                if self.expr_suspends(value) || self.expr_suspends(target) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(value, live);
                self.backward_expr(target, live);
                collect_expr_reads(value, live);
                collect_expr_reads(target, live);
            }
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
        }
    }

    fn backward_cond(&mut self, cond: &'a ast::Condition, live: &mut HashSet<&'a str>) {
        match cond {
            ast::Condition::Expression(e) => {
                if self.expr_suspends(e) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(e, live);
                collect_expr_reads(e, live);
            }
            ast::Condition::Let { pattern, value } => {
                let mut defs = HashSet::new();
                collect_pattern_defs(pattern, &mut defs);
                for d in defs {
                    live.remove(d);
                }
                if self.expr_suspends(value) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(value, live);
                collect_expr_reads(value, live);
            }
        }
    }

    fn backward_expr(&mut self, e: &'a ast::Expr, live: &mut HashSet<&'a str>) {
        match &e.kind {
            ast::ExprKind::Merge { body, .. }
            | ast::ExprKind::Block { block: body, .. }
            | ast::ExprKind::SerialBlock { body, .. }
            | ast::ExprKind::MetaBlock(body) => {
                self.backward_block(body, live);
            }
            ast::ExprKind::Match { value, arms } => {
                let mut arm_union = HashSet::new();
                for arm in arms {
                    let mut arm_live = live.clone();
                    self.backward_arrow(&arm.body, &mut arm_live);
                    if let Some(g) = &arm.guard {
                        if self.expr_suspends(g) {
                            self.pin_live_vars(&arm_live);
                        }
                        collect_expr_reads(g, &mut arm_live);
                    }
                    let mut defs = HashSet::new();
                    collect_pattern_defs(&arm.pattern, &mut defs);
                    for d in defs {
                        arm_live.remove(d);
                    }
                    arm_union.extend(arm_live);
                }
                *live = arm_union;
                if self.expr_suspends(value) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(value, live);
                collect_expr_reads(value, live);
            }
            ast::ExprKind::Select { arms } => {
                self.pin_live_vars(live);
                for arm in arms {
                    let mut arm_live = live.clone();
                    self.backward_arrow(&arm.handler, &mut arm_live);
                    collect_expr_reads(&arm.candidate, live);
                }
            }
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                let mut lt = live.clone();
                if self.expr_suspends(then_value) {
                    self.pin_live_vars(&lt);
                }
                self.backward_expr(then_value, &mut lt);
                collect_expr_reads(then_value, &mut lt);
                let mut le = live.clone();
                if self.expr_suspends(else_value) {
                    self.pin_live_vars(&le);
                }
                self.backward_expr(else_value, &mut le);
                collect_expr_reads(else_value, &mut le);
                live.clear();
                live.extend(lt);
                live.extend(le);
                if self.expr_suspends(condition) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(condition, live);
                collect_expr_reads(condition, live);
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Group(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    fn backward_arrow(&mut self, body: &'a ast::ArrowBody, live: &mut HashSet<&'a str>) {
        match body {
            ast::ArrowBody::Expression(e) => {
                if self.expr_suspends(e) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(e, live);
                collect_expr_reads(e, live);
            }
            ast::ArrowBody::Block(b) => self.backward_block(b, live),
            ast::ArrowBody::ValueBlock { block, tail, .. } => {
                if self.expr_suspends(tail) {
                    self.pin_live_vars(live);
                }
                self.backward_expr(tail, live);
                collect_expr_reads(tail, live);
                self.backward_block(block, live);
            }
        }
    }
}

fn collect_pattern_defs<'a>(pat: &'a ast::Pattern, out: &mut HashSet<&'a str>) {
    match &pat.kind {
        ast::PatternKind::Name(n) => {
            out.insert(n.as_str());
        }
        ast::PatternKind::BindRef { pattern, .. }
        | ast::PatternKind::BindSome { pattern }
        | ast::PatternKind::Deref { pattern, .. }
        | ast::PatternKind::ErrorArm { pattern, .. } => collect_pattern_defs(pattern, out),
        ast::PatternKind::Tuple(ps) | ast::PatternKind::Constructor { arguments: ps, .. } => {
            for p in ps {
                collect_pattern_defs(p, out);
            }
        }
        ast::PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                collect_pattern_defs(&f.pattern, out);
            }
        }
        ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
    }
}

fn collect_block_reads<'a>(block: &'a ast::Block, out: &mut HashSet<&'a str>) {
    for stmt in &block.statements {
        collect_stmt_reads(stmt, out);
    }
}

fn collect_stmt_reads<'a>(stmt: &'a ast::Stmt, out: &mut HashSet<&'a str>) {
    match &stmt.kind {
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Yield(value)
        | ast::StmtKind::Expression(value) => collect_expr_reads(value, out),
        ast::StmtKind::Return(opt) => {
            if let Some(e) = opt {
                collect_expr_reads(e, out);
            }
        }
        ast::StmtKind::Defer(b)
        | ast::StmtKind::Loop { body: b, .. }
        | ast::StmtKind::Unsafe(b) => {
            collect_block_reads(b, out);
        }
        ast::StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            match condition {
                ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                    collect_expr_reads(e, out);
                }
            }
            collect_block_reads(then_body, out);
            if let Some(eb) = else_body {
                match eb {
                    ast::ElseBranch::Block(b) => collect_block_reads(b, out),
                    ast::ElseBranch::If(s) => collect_stmt_reads(s, out),
                }
            }
        }
        ast::StmtKind::While {
            condition, body, ..
        } => {
            match condition {
                ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                    collect_expr_reads(e, out);
                }
            }
            collect_block_reads(body, out);
        }
        ast::StmtKind::For { iterable, body, .. } => {
            collect_expr_reads(iterable, out);
            collect_block_reads(body, out);
        }
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::XorAssign { target, value }
        | ast::StmtKind::CoalesceAssign { target, value } => {
            collect_expr_reads(target, out);
            collect_expr_reads(value, out);
        }
        ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
    }
}

fn collect_arrow_reads<'a>(body: &'a ast::ArrowBody, out: &mut HashSet<&'a str>) {
    match body {
        ast::ArrowBody::Expression(e) => collect_expr_reads(e, out),
        ast::ArrowBody::Block(b) => collect_block_reads(b, out),
        ast::ArrowBody::ValueBlock { block, tail, .. } => {
            collect_block_reads(block, out);
            collect_expr_reads(tail, out);
        }
    }
}

fn collect_expr_reads<'a>(e: &'a ast::Expr, out: &mut HashSet<&'a str>) {
    match &e.kind {
        ast::ExprKind::Name(n) => {
            out.insert(n.as_str());
        }
        ast::ExprKind::ReceiverMember(_) => {
            out.insert("self");
        }
        ast::ExprKind::Group(x)
        | ast::ExprKind::Ascribed { value: x, .. }
        | ast::ExprKind::Not { expr: x }
        | ast::ExprKind::Neg { expr: x }
        | ast::ExprKind::Borrow { expr: x, .. }
        | ast::ExprKind::Deref { expr: x }
        | ast::ExprKind::Place { expr: x, .. }
        | ast::ExprKind::AddrOf { expr: x, .. }
        | ast::ExprKind::Propagate { expr: x }
        | ast::ExprKind::Member { object: x, .. }
        | ast::ExprKind::TypeApply { callee: x, .. } => collect_expr_reads(x, out),
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_reads(expr, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Index { index, .. } => collect_expr_reads(index, out),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_reads(s, out);
                        }
                        if let Some(e) = end {
                            collect_expr_reads(e, out);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_reads(&a.value, out);
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
        }
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => {
            collect_expr_reads(left, out);
            collect_expr_reads(right, out);
        }
        ast::ExprKind::Slice { object, start, end } => {
            collect_expr_reads(object, out);
            if let Some(s) = start {
                collect_expr_reads(s, out);
            }
            if let Some(e) = end {
                collect_expr_reads(e, out);
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            collect_expr_reads(callee, out);
            for a in arguments {
                collect_expr_reads(&a.value, out);
            }
        }
        ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
            for x in es {
                collect_expr_reads(x, out);
            }
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_reads(t, out);
            }
            if let Some(b) = base {
                collect_expr_reads(b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_reads(v, out);
                } else {
                    out.insert(f.name.as_str());
                }
            }
        }
        ast::ExprKind::Closure { body, .. } => collect_arrow_reads(body, out),
        ast::ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_expr_reads(condition, out);
            collect_expr_reads(then_value, out);
            collect_expr_reads(else_value, out);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_expr_reads(value, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_expr_reads(g, out);
                }
                collect_arrow_reads(&a.body, out);
            }
        }
        ast::ExprKind::Merge { body, .. }
        | ast::ExprKind::SyncBlock { block: body }
        | ast::ExprKind::SerialBlock { body, .. }
        | ast::ExprKind::Block { block: body, .. }
        | ast::ExprKind::MetaBlock(body) => collect_block_reads(body, out),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => collect_expr_reads(ex, out),
            ast::GoBody::Block(b) => collect_block_reads(b, out),
        },
        ast::ExprKind::Select { arms } => {
            for a in arms {
                collect_expr_reads(&a.candidate, out);
                collect_arrow_reads(&a.handler, out);
            }
        }
        ast::ExprKind::Return(opt) => {
            if let Some(x) = opt {
                collect_expr_reads(x, out);
            }
        }
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Break(_)
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

/// Computes fast AST-level interprocedural `domain_borrow_deps`, `placing_scope_params`,
/// and `task_scope_params` across all loaded modules.
pub(crate) fn compute_program_body_effects(
    modules: &[ModuleInput<'_>],
    susp_summaries: &[ModuleSuspendSummary],
) -> ProgramBodyEffects {
    let mod_count = modules.len();
    let mut path_to_mod: HashMap<&str, usize> = HashMap::with_capacity(mod_count);
    for (i, m) in modules.iter().enumerate() {
        path_to_mod.insert(m.path.as_str(), i);
    }

    let mut import_aliases: Vec<HashMap<&str, usize>> = vec![HashMap::new(); mod_count];
    let mut fns: Vec<AstFnEntry<'_>> = Vec::new();
    let mut scalar_fields: HashSet<(usize, &str, &str)> = HashSet::new();
    let mut field_is_ref: HashSet<(usize, &str, &str)> = HashSet::new();

    for (mi, m) in modules.iter().enumerate() {
        for item in &m.ast.items {
            match &item.kind {
                ast::ItemKind::Import(imp) => {
                    let alias = imp
                        .alias
                        .as_deref()
                        .or_else(|| imp.path.last().map(String::as_str));
                    if let Some(a) = alias {
                        let full = imp.path.join(".");
                        if let Some(&tgt) = path_to_mod.get(full.as_str()) {
                            import_aliases[mi].insert(a, tgt);
                        }
                    }
                }
                ast::ItemKind::Function(f) => {
                    fns.push(AstFnEntry {
                        mod_idx: mi,
                        name: f.name.as_str(),
                        owner: None,
                        f,
                        enclosing_generics: &[],
                    });
                }
                ast::ItemKind::Aggregate(agg) => {
                    for fld in &agg.fields {
                        if type_ref_is_primitive_scalar(&fld.ty) {
                            scalar_fields.insert((mi, agg.name.as_str(), fld.name.as_str()));
                        } else if type_ref_is_ref(&fld.ty) {
                            field_is_ref.insert((mi, agg.name.as_str(), fld.name.as_str()));
                        }
                    }
                    for mem in &agg.methods {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push(AstFnEntry {
                                mod_idx: mi,
                                name: f.name.as_str(),
                                owner: Some(agg.name.as_str()),
                                f,
                                enclosing_generics: &agg.generics,
                            });
                        }
                    }
                }
                ast::ItemKind::Impl(imp) => {
                    let owner = extract_type_tail(&imp.target);
                    for mem in &imp.members {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push(AstFnEntry {
                                mod_idx: mi,
                                name: f.name.as_str(),
                                owner,
                                f,
                                enclosing_generics: &imp.generics,
                            });
                        }
                    }
                }
                ast::ItemKind::Trait(tr) => {
                    for mem in &tr.members {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push(AstFnEntry {
                                mod_idx: mi,
                                name: f.name.as_str(),
                                owner: Some(tr.name.as_str()),
                                f,
                                enclosing_generics: &tr.generics,
                            });
                        }
                    }
                }
                ast::ItemKind::Enum(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }

    let fn_count = fns.len();
    let mut fn_by_mod_name: HashMap<(usize, &str), Vec<usize>> = HashMap::new();
    let mut fn_by_short_name: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut returns_primitive_scalar: HashSet<usize> = HashSet::new();

    for (fi, entry) in fns.iter().enumerate() {
        if entry.owner.is_none() {
            fn_by_mod_name
                .entry((entry.mod_idx, entry.name))
                .or_default()
                .push(fi);
        }
        fn_by_short_name.entry(entry.name).or_default().push(fi);
        let is_scalar_ret = match &entry.f.return_type {
            None => true,
            Some(rt) => type_ref_is_primitive_scalar(rt),
        };
        if is_scalar_ret {
            returns_primitive_scalar.insert(fi);
        }
    }

    let index = EffectsIndex {
        import_aliases,
        fn_by_mod_name,
        fn_by_short_name,
        returns_primitive_scalar,
        scalar_fields,
        field_is_ref,
    };

    let mut pinned_sets: Vec<BTreeSet<BorrowOrigin>> = vec![BTreeSet::new(); fn_count];
    let mut returned_sets: Vec<BTreeSet<BorrowOrigin>> = vec![BTreeSet::new(); fn_count];
    let mut placing_sets: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); fn_count];
    let mut task_scope_sets: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); fn_count];
    let mut fn_param_regions: Vec<Vec<Option<u32>>> = vec![Vec::new(); fn_count];
    let mut fn_call_sites: Vec<Vec<CallSite>> = vec![Vec::new(); fn_count];
    let mut fn_ret_task_region: Vec<Option<u32>> = vec![None; fn_count];

    for (fi, entry) in fns.iter().enumerate() {
        let f = entry.f;
        let susp = &susp_summaries[entry.mod_idx];
        let fn_may_susp = susp.may_suspend(f)
            || !susp.invoked_params(f).is_empty()
            || !susp.invoked_param_methods(f).is_empty();

        // Collect scope/region parameter indices and type parameter names.
        let mut region_by_name: HashMap<&str, u32> = HashMap::new();
        let mut type_params: Vec<&str> = Vec::new();
        let mut reg_counter = 0u32;
        for gp in entry.enclosing_generics.iter().chain(f.generics.iter()) {
            match &gp.kind {
                ast::GenericParamKind::Scope => {
                    region_by_name.insert(gp.name.as_str(), reg_counter);
                    reg_counter += 1;
                }
                ast::GenericParamKind::Type(_) => {
                    type_params.push(gp.name.as_str());
                }
                ast::GenericParamKind::Const(_) => {}
            }
        }

        // Track Task<@s, T> return region for `task_scope_params` propagation.
        if let Some(rt) = &f.return_type
            && let ast::TypeKind::Named { path, args } = &rt.kind
            && path.last().map(String::as_str) == Some("Task")
        {
            for a in args {
                if let ast::GenericArg::Scope(sr) = a
                    && let Some(first) = sr.path.first()
                    && let Some(&ri) = region_by_name.get(first.as_str())
                {
                    fn_ret_task_region[fi] = Some(ri);
                    break;
                }
            }
        }

        let mut var_borrow_origins: HashMap<&str, BTreeSet<BorrowOrigin>> = HashMap::new();
        let mut var_scope_origins: HashMap<&str, BTreeSet<BorrowOrigin>> = HashMap::new();
        let mut var_scope_region: HashMap<&str, u32> = HashMap::new();
        let mut param_regs: Vec<Option<u32>> = Vec::with_capacity(f.params.len());

        for (pi, p) in f.params.iter().enumerate() {
            let mut regs = BTreeSet::new();
            collect_scope_regions_in_type(&p.ty, &region_by_name, &mut regs);
            let first_reg = regs.iter().next().copied();
            param_regs.push(first_reg);
            if let Some(r) = first_reg {
                var_scope_region.insert(p.name.as_str(), r);
            }
            let mut so = BTreeSet::new();
            for &r in &regs {
                so.insert(BorrowOrigin::Region(r));
            }
            so.insert(BorrowOrigin::Param(pi));
            var_scope_origins.insert(p.name.as_str(), so);

            if type_ref_may_carry_borrow_directly(&p.ty, &type_params) {
                let mut bo = BTreeSet::new();
                bo.insert(BorrowOrigin::Param(pi));
                if type_ref_is_ref(&p.ty) {
                    for &r in &regs {
                        bo.insert(BorrowOrigin::Region(r));
                    }
                }
                var_borrow_origins.insert(p.name.as_str(), bo);
            }
        }
        fn_param_regions[fi] = param_regs;

        let has_non_scalar_return = !index.returns_primitive_scalar.contains(&fi);
        // Fast path: if function cannot suspend, has no scope params, and returns a primitive
        // scalar, it cannot have domain_borrow_deps, placing_scope_params, or task_scope_params!
        if !fn_may_susp && reg_counter == 0 && !has_non_scalar_return {
            continue;
        }

        let mut analysis = FnEffectsAnalysis {
            mod_idx: entry.mod_idx,
            index: &index,
            susp_summaries,
            fns: &fns,
            region_by_name,
            var_borrow_origins,
            var_scope_origins,
            var_scope_region,
            defer_vars: HashSet::new(),
            pinned: BTreeSet::new(),
            returned: BTreeSet::new(),
            direct_placing: BTreeSet::new(),
            direct_task_scopes: BTreeSet::new(),
            call_sites: Vec::new(),
            has_non_scalar_return,
            callee_may_suspend_any: fn_may_susp,
        };

        match &f.body {
            ast::FunctionBody::Block(b) => {
                analysis.forward_block(b);
                if fn_may_susp {
                    let mut live = HashSet::new();
                    analysis.backward_block(b, &mut live);
                }
            }
            ast::FunctionBody::Expression(e) => {
                analysis.forward_expr(e);
                if has_non_scalar_return {
                    let bo = analysis.expr_value_borrow_origins(e);
                    analysis.returned.extend(bo);
                }
                if fn_may_susp {
                    let mut live = HashSet::new();
                    analysis.backward_expr(e, &mut live);
                }
            }
            ast::FunctionBody::Declaration => {}
        }

        pinned_sets[fi] = analysis.pinned;
        returned_sets[fi] = analysis.returned;
        placing_sets[fi] = analysis.direct_placing;
        task_scope_sets[fi] = analysis.direct_task_scopes;
        fn_call_sites[fi] = analysis.call_sites;
    }

    // Interprocedural monotone fixed-point propagation for pinned domain borrows,
    // placing_scope_params, and task_scope_params.
    loop {
        let mut changed = false;
        for fi in 0..fn_count {
            if fn_call_sites[fi].is_empty() {
                continue;
            }
            for cs in &fn_call_sites[fi] {
                for &gi in &cs.callee_indices {
                    if gi == fi {
                        continue;
                    }
                    // 1. Propagate `pinned` origins across call arguments.
                    if !pinned_sets[gi].is_empty() {
                        let g_pinned: Vec<BorrowOrigin> = pinned_sets[gi].iter().copied().collect();
                        for orig in g_pinned {
                            match orig {
                                BorrowOrigin::Param(arg_pos) => {
                                    if let Some(arg_so) = cs.arg_scope_origins.get(arg_pos) {
                                        for &o in arg_so {
                                            if pinned_sets[fi].insert(o) {
                                                changed = true;
                                            }
                                        }
                                    }
                                    if let Some(arg_bo) = cs.arg_borrow_origins.get(arg_pos) {
                                        for &o in arg_bo {
                                            if pinned_sets[fi].insert(o) {
                                                changed = true;
                                            }
                                        }
                                    }
                                }
                                BorrowOrigin::Region(gr) => {
                                    // Map callee scope region `gr` to caller's argument scope region.
                                    for (arg_pos, g_preg) in fn_param_regions[gi].iter().enumerate()
                                    {
                                        if *g_preg == Some(gr)
                                            && let Some(arg_so) = cs.arg_scope_origins.get(arg_pos)
                                        {
                                            for &o in arg_so {
                                                if pinned_sets[fi].insert(o) {
                                                    changed = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // 2. Propagate `placing_scope_params`.
                    if !placing_sets[gi].is_empty() {
                        for (arg_pos, g_preg) in fn_param_regions[gi].iter().enumerate() {
                            if let Some(gr) = g_preg
                                && placing_sets[gi].contains(gr)
                                && let Some(Some(fr)) = cs.arg_is_direct_scope_param.get(arg_pos)
                                && placing_sets[fi].insert(*fr)
                            {
                                changed = true;
                            }
                        }
                    }
                    // 3. Propagate `task_scope_params`.
                    if !task_scope_sets[gi].is_empty()
                        && let Some(ret_reg) = fn_ret_task_region[fi]
                        && task_scope_sets[fi].insert(ret_reg)
                    {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut by_fn_ptr = HashMap::with_capacity(fn_count);
    for (fi, entry) in fns.iter().enumerate() {
        let mut deps = Vec::new();
        for &o in &pinned_sets[fi] {
            match o {
                BorrowOrigin::Region(r) => deps.push(AstDomainBorrowDep::DomainParam(r)),
                BorrowOrigin::Param(pi) => deps.push(AstDomainBorrowDep::ParamAcrossSuspend(pi)),
            }
        }
        for &o in &returned_sets[fi] {
            if let BorrowOrigin::Param(pi) = o {
                deps.push(AstDomainBorrowDep::ReturnFlow(pi));
            }
        }
        deps.sort();
        deps.dedup();
        let placing_scope_params: Vec<u32> = placing_sets[fi].iter().copied().collect();
        let task_scope_params: Vec<u32> = task_scope_sets[fi].iter().copied().collect();
        if !deps.is_empty() || !placing_scope_params.is_empty() || !task_scope_params.is_empty() {
            by_fn_ptr.insert(
                entry.f as *const ast::Function as usize,
                FnBodyEffects {
                    domain_borrow_deps: deps,
                    placing_scope_params,
                    task_scope_params,
                },
            );
        }
    }
    ProgramBodyEffects { by_fn_ptr }
}

// ---------------------------------------------------------------------------
// Per-trait / per-type / blanket-member coherence bucketing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ItemTarget {
    Local(usize, String),
    Builtin(String),
}

struct ModuleCoherenceInfo<'a> {
    import_aliases: HashMap<&'a str, usize>,
    defined_types: HashSet<&'a str>,
    defined_traits: HashSet<&'a str>,
    type_aliases: HashMap<&'a str, &'a ast::TypeRef>,
    trait_members: HashMap<&'a str, Vec<String>>,
}

type TypeImplRef = (Option<CanonKey>, Option<String>, Vec<ItemTarget>);

struct ItemDepGraph {
    /// For each item `(mod_idx, item_name)`: canonical items referenced by its signature/fields.
    item_refs: HashMap<(usize, String), Vec<ItemTarget>>,
    /// For each nominal type `(mod_idx, type_name)`: `(trait_opt, member_name, referenced_items)`
    /// from inherent and trait impls targeting that type.
    type_impl_refs: HashMap<CanonKey, Vec<TypeImplRef>>,
}

pub(crate) struct CoherenceIndex {
    empty_mod_coherence_fp: Fingerprint,
    has_any_bucket: bool,
    module_coherence_fps: Vec<Fingerprint>,
}

impl CoherenceIndex {
    pub(crate) fn module_coherence_fp(&self, mod_idx: usize) -> Fingerprint {
        if !self.has_any_bucket {
            return self.empty_mod_coherence_fp;
        }
        self.module_coherence_fps
            .get(mod_idx)
            .copied()
            .unwrap_or(self.empty_mod_coherence_fp)
    }

    pub(crate) fn build(
        modules: &[ModuleInput<'_>],
        source_texts: &[&str],
        suspend_summaries: &[ModuleSuspendSummary],
        effects: &ProgramBodyEffects,
    ) -> Self {
        let mod_count = modules.len();
        let mut path_to_mod: HashMap<&str, usize> = HashMap::with_capacity(mod_count);
        for (i, m) in modules.iter().enumerate() {
            path_to_mod.insert(m.path.as_str(), i);
        }

        // 1. Collect per-module imports, defined types/traits, type aliases, and trait member names.
        let mut mod_infos: Vec<ModuleCoherenceInfo<'_>> = Vec::with_capacity(mod_count);
        for m in modules {
            let mut info = ModuleCoherenceInfo {
                import_aliases: HashMap::new(),
                defined_types: HashSet::new(),
                defined_traits: HashSet::new(),
                type_aliases: HashMap::new(),
                trait_members: HashMap::new(),
            };
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Import(imp) => {
                        let alias = imp
                            .alias
                            .as_deref()
                            .or_else(|| imp.path.last().map(String::as_str));
                        if let Some(a) = alias {
                            let full = imp.path.join(".");
                            if let Some(&tgt) = path_to_mod.get(full.as_str()) {
                                info.import_aliases.insert(a, tgt);
                            }
                        }
                    }
                    ast::ItemKind::Aggregate(agg) => {
                        info.defined_types.insert(agg.name.as_str());
                    }
                    ast::ItemKind::Enum(en) => {
                        info.defined_types.insert(en.name.as_str());
                    }
                    ast::ItemKind::TypeAlias(ta) => {
                        info.defined_types.insert(ta.name.as_str());
                        if let Some(val) = &ta.value {
                            info.type_aliases.insert(ta.name.as_str(), val);
                        }
                    }
                    ast::ItemKind::Trait(tr) => {
                        info.defined_traits.insert(tr.name.as_str());
                        let mut mnames = Vec::new();
                        for mem in &tr.members {
                            match &mem.kind {
                                ast::ItemKind::Function(f) => mnames.push(f.name.clone()),
                                ast::ItemKind::TypeAlias(ta) => mnames.push(ta.name.clone()),
                                ast::ItemKind::Const(c) => mnames.push(c.name.clone()),
                                ast::ItemKind::Import(_)
                                | ast::ItemKind::Aggregate(_)
                                | ast::ItemKind::Enum(_)
                                | ast::ItemKind::Trait(_)
                                | ast::ItemKind::Impl(_)
                                | ast::ItemKind::Extern { .. }
                                | ast::ItemKind::Meta(_) => {}
                            }
                        }
                        info.trait_members.insert(tr.name.as_str(), mnames);
                    }
                    ast::ItemKind::Function(_)
                    | ast::ItemKind::Impl(_)
                    | ast::ItemKind::Const(_)
                    | ast::ItemKind::Extern { .. }
                    | ast::ItemKind::Meta(_) => {}
                }
            }
            mod_infos.push(info);
        }

        // 2. Bucket every `ItemKind::Impl` across the program into per-trait, per-type,
        //    blanket-member, and fail-closed global fallback buckets.
        let mut trait_entries: BTreeMap<CanonKey, Vec<Fingerprint>> = BTreeMap::new();
        let mut type_entries: BTreeMap<CanonKey, Vec<Fingerprint>> = BTreeMap::new();
        let mut blanket_member_entries: BTreeMap<String, Vec<Fingerprint>> = BTreeMap::new();
        let mut fallback_entries: Vec<Fingerprint> = Vec::new();
        let mut type_impl_refs: HashMap<CanonKey, Vec<TypeImplRef>> = HashMap::new();

        let empty_susp = ModuleSuspendSummary::default();
        for (mi, m) in modules.iter().enumerate() {
            let src = source_texts.get(mi).copied().unwrap_or("");
            let susp = suspend_summaries.get(mi).unwrap_or(&empty_susp);
            for item in &m.ast.items {
                let ast::ItemKind::Impl(imp) = &item.kind else {
                    continue;
                };
                // Compute deterministic, span-offset-independent fingerprint of this impl block.
                let mut hi = FingerprintBuilder::new();
                hi.update(b"zil-coherence-impl-v3\0");
                hash_str(&mut hi, &m.path);
                hash_impl_with_effects(&mut hi, imp, &item.attributes, src, susp, effects);
                let imp_fp = hi.digest();

                let mut impl_type_params: Vec<&str> = Vec::new();
                for gp in &imp.generics {
                    if matches!(gp.kind, ast::GenericParamKind::Type(_)) {
                        impl_type_params.push(gp.name.as_str());
                    }
                }

                // Collect referenced items from this impl's signatures for BFS closure.
                let mut sig_refs = Vec::new();
                collect_type_ref_targets(
                    mi,
                    &imp.target,
                    modules,
                    &path_to_mod,
                    &mod_infos,
                    &mut sig_refs,
                );
                if let Some(tt) = &imp.trait_type {
                    collect_type_ref_targets(
                        mi,
                        tt,
                        modules,
                        &path_to_mod,
                        &mod_infos,
                        &mut sig_refs,
                    );
                }
                for mem in &imp.members {
                    match &mem.kind {
                        ast::ItemKind::Function(f) => {
                            if imp.trait_type.is_some() || mem.public {
                                collect_fn_sig_targets(
                                    mi,
                                    f,
                                    modules,
                                    &path_to_mod,
                                    &mod_infos,
                                    &mut sig_refs,
                                );
                            }
                        }
                        ast::ItemKind::TypeAlias(ta) => {
                            if let Some(v) = &ta.value {
                                collect_type_ref_targets(
                                    mi,
                                    v,
                                    modules,
                                    &path_to_mod,
                                    &mod_infos,
                                    &mut sig_refs,
                                );
                            }
                        }
                        ast::ItemKind::Const(c) => {
                            if let Some(t) = &c.ty {
                                collect_type_ref_targets(
                                    mi,
                                    t,
                                    modules,
                                    &path_to_mod,
                                    &mod_infos,
                                    &mut sig_refs,
                                );
                            }
                        }
                        ast::ItemKind::Import(_)
                        | ast::ItemKind::Aggregate(_)
                        | ast::ItemKind::Enum(_)
                        | ast::ItemKind::Trait(_)
                        | ast::ItemKind::Impl(_)
                        | ast::ItemKind::Extern { .. }
                        | ast::ItemKind::Meta(_) => {}
                    }
                }

                // Classify target type: concrete nominal/builtin key vs blanket/non-nominal.
                let target_key = resolve_impl_target_key(
                    mi,
                    &imp.target,
                    &impl_type_params,
                    modules,
                    &path_to_mod,
                    &mod_infos,
                    0,
                );

                if let Some(trait_ty) = &imp.trait_type {
                    let trait_key_and_mod =
                        resolve_trait_key(mi, trait_ty, modules, &path_to_mod, &mod_infos);

                    // Negative capability impl (`impl !Send`, `impl !Share`) or `impl Drop` / `impl Linear`:
                    // these attach directly to the target nominal type.
                    let is_type_attached_builtin = imp.negative
                        || trait_key_and_mod.as_ref().is_some_and(|(tk, _)| {
                            tk.mod_path.is_empty()
                                && matches!(tk.name.as_str(), "Drop" | "Linear" | "Send" | "Share")
                        });
                    if is_type_attached_builtin {
                        if let Some(tkey) = target_key {
                            type_entries.entry(tkey).or_default().push(imp_fp);
                        } else {
                            fallback_entries.push(imp_fp);
                        }
                        continue;
                    }

                    if let Some((tkey_trait, trait_mod_opt)) = trait_key_and_mod {
                        // Every trait impl (concrete OR blanket) lives in `trait_buckets[Trait]`.
                        trait_entries
                            .entry(tkey_trait.clone())
                            .or_default()
                            .push(imp_fp);

                        if let Some(tkey_target) = target_key {
                            // Concrete target type: also index under `type_buckets[Target]`.
                            type_entries
                                .entry(tkey_target.clone())
                                .or_default()
                                .push(imp_fp);
                            // Record impl edges for BFS closure from Target -> Trait.
                            let entry = type_impl_refs.entry(tkey_target).or_default();
                            if imp.members.is_empty() {
                                entry.push((Some(tkey_trait.clone()), None, sig_refs));
                            } else {
                                for mem in &imp.members {
                                    let mname = match &mem.kind {
                                        ast::ItemKind::Function(f) => Some(f.name.clone()),
                                        ast::ItemKind::TypeAlias(ta) => Some(ta.name.clone()),
                                        ast::ItemKind::Const(c) => Some(c.name.clone()),
                                        ast::ItemKind::Import(_)
                                        | ast::ItemKind::Aggregate(_)
                                        | ast::ItemKind::Enum(_)
                                        | ast::ItemKind::Trait(_)
                                        | ast::ItemKind::Impl(_)
                                        | ast::ItemKind::Extern { .. }
                                        | ast::ItemKind::Meta(_) => None,
                                    };
                                    entry.push((Some(tkey_trait.clone()), mname, sig_refs.clone()));
                                }
                            }
                        } else {
                            // Blanket trait impl (`impl<U> Trait for U` or structural target):
                            // If compiler lang trait or unknown trait members, fail closed;
                            // otherwise index under every method/assoc member name of `Trait`.
                            if is_lang_trait_key(&tkey_trait) {
                                fallback_entries.push(imp_fp);
                            } else {
                                let mut indexed_member = false;
                                if let Some(tmi) = trait_mod_opt
                                    && let Some(mnames) =
                                        mod_infos[tmi].trait_members.get(tkey_trait.name.as_str())
                                {
                                    for mn in mnames {
                                        blanket_member_entries
                                            .entry(mn.clone())
                                            .or_default()
                                            .push(imp_fp);
                                        indexed_member = true;
                                    }
                                }
                                // Also index explicit impl member names in case of external trait.
                                for mem in &imp.members {
                                    let mname = match &mem.kind {
                                        ast::ItemKind::Function(f) => Some(&f.name),
                                        ast::ItemKind::TypeAlias(ta) => Some(&ta.name),
                                        ast::ItemKind::Const(c) => Some(&c.name),
                                        ast::ItemKind::Import(_)
                                        | ast::ItemKind::Aggregate(_)
                                        | ast::ItemKind::Enum(_)
                                        | ast::ItemKind::Trait(_)
                                        | ast::ItemKind::Impl(_)
                                        | ast::ItemKind::Extern { .. }
                                        | ast::ItemKind::Meta(_) => None,
                                    };
                                    if let Some(mn) = mname {
                                        blanket_member_entries
                                            .entry(mn.clone())
                                            .or_default()
                                            .push(imp_fp);
                                        indexed_member = true;
                                    }
                                }
                                if !indexed_member {
                                    fallback_entries.push(imp_fp);
                                }
                            }
                        }
                    } else {
                        fallback_entries.push(imp_fp);
                    }
                } else {
                    // Inherent impl (`impl Target { ... }`).
                    if let Some(tkey_target) = target_key {
                        type_entries
                            .entry(tkey_target.clone())
                            .or_default()
                            .push(imp_fp);
                        let entry = type_impl_refs.entry(tkey_target).or_default();
                        for mem in &imp.members {
                            if mem.public
                                && let ast::ItemKind::Function(f) = &mem.kind
                            {
                                entry.push((None, Some(f.name.clone()), sig_refs.clone()));
                            }
                        }
                    } else {
                        fallback_entries.push(imp_fp);
                    }
                }
            }
        }

        let fold_bucket = |tag: &[u8], mut entries: Vec<Fingerprint>| -> Fingerprint {
            entries.sort_unstable_by_key(|a| a.0);
            let mut h = FingerprintBuilder::new();
            h.update(tag);
            h.update(&(entries.len() as u64).to_le_bytes());
            for fp in entries {
                h.update(&fp.0);
            }
            h.digest()
        };

        let trait_buckets: BTreeMap<CanonKey, Fingerprint> = trait_entries
            .into_iter()
            .map(|(k, v)| (k, fold_bucket(b"zil-coh-tr-v3\0", v)))
            .collect();
        let type_buckets: BTreeMap<CanonKey, Fingerprint> = type_entries
            .into_iter()
            .map(|(k, v)| (k, fold_bucket(b"zil-coh-ty-v3\0", v)))
            .collect();
        let blanket_member_buckets: BTreeMap<String, Fingerprint> = blanket_member_entries
            .into_iter()
            .map(|(k, v)| (k, fold_bucket(b"zil-coh-bm-v3\0", v)))
            .collect();
        let global_fallback_fp = fold_bucket(b"zil-coh-fb-v3\0", fallback_entries);
        let empty_mod_coherence_fp = {
            let mut hc = FingerprintBuilder::new();
            hc.update(b"zil-mod-coherence-v3\0");
            hc.update(&global_fallback_fp.0);
            hc.update(&0u64.to_le_bytes());
            hc.update(&0u64.to_le_bytes());
            hc.update(&0u64.to_le_bytes());
            hc.digest()
        };

        let has_any_bucket = !trait_buckets.is_empty()
            || !type_buckets.is_empty()
            || !blanket_member_buckets.is_empty();

        if !has_any_bucket {
            return Self {
                empty_mod_coherence_fp,
                has_any_bucket: false,
                module_coherence_fps: Vec::new(),
            };
        }

        // 3. Build compact per-item signature reference graph once for the whole program.
        let mut item_refs: HashMap<(usize, String), Vec<ItemTarget>> = HashMap::new();
        for (mi, m) in modules.iter().enumerate() {
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Function(f) => {
                        let mut refs = Vec::new();
                        collect_fn_sig_targets(mi, f, modules, &path_to_mod, &mod_infos, &mut refs);
                        item_refs.insert((mi, f.name.clone()), refs);
                    }
                    ast::ItemKind::Extern { function, .. } => {
                        let mut refs = Vec::new();
                        collect_fn_sig_targets(
                            mi,
                            function,
                            modules,
                            &path_to_mod,
                            &mod_infos,
                            &mut refs,
                        );
                        item_refs.insert((mi, function.name.clone()), refs);
                    }
                    ast::ItemKind::Aggregate(agg) => {
                        let mut refs = Vec::new();
                        collect_generic_param_targets(
                            mi,
                            &agg.generics,
                            modules,
                            &path_to_mod,
                            &mod_infos,
                            &mut refs,
                        );
                        for fld in &agg.fields {
                            collect_type_ref_targets(
                                mi,
                                &fld.ty,
                                modules,
                                &path_to_mod,
                                &mod_infos,
                                &mut refs,
                            );
                        }
                        for mem in &agg.methods {
                            if mem.public
                                && let ast::ItemKind::Function(f) = &mem.kind
                            {
                                collect_fn_sig_targets(
                                    mi,
                                    f,
                                    modules,
                                    &path_to_mod,
                                    &mod_infos,
                                    &mut refs,
                                );
                            }
                        }
                        item_refs.insert((mi, agg.name.clone()), refs);
                    }
                    ast::ItemKind::Enum(en) => {
                        let mut refs = Vec::new();
                        collect_generic_param_targets(
                            mi,
                            &en.generics,
                            modules,
                            &path_to_mod,
                            &mod_infos,
                            &mut refs,
                        );
                        for v in &en.variants {
                            match &v.fields {
                                ast::VariantFields::Unit => {}
                                ast::VariantFields::Tuple(fs) => {
                                    for f in fs {
                                        collect_type_ref_targets(
                                            mi,
                                            &f.ty,
                                            modules,
                                            &path_to_mod,
                                            &mod_infos,
                                            &mut refs,
                                        );
                                    }
                                }
                                ast::VariantFields::Record(fs) => {
                                    for f in fs {
                                        collect_type_ref_targets(
                                            mi,
                                            &f.ty,
                                            modules,
                                            &path_to_mod,
                                            &mod_infos,
                                            &mut refs,
                                        );
                                    }
                                }
                            }
                        }
                        item_refs.insert((mi, en.name.clone()), refs);
                    }
                    ast::ItemKind::Trait(tr) => {
                        let mut refs = Vec::new();
                        collect_generic_param_targets(
                            mi,
                            &tr.generics,
                            modules,
                            &path_to_mod,
                            &mod_infos,
                            &mut refs,
                        );
                        for b in &tr.bounds {
                            collect_type_ref_targets(
                                mi,
                                b,
                                modules,
                                &path_to_mod,
                                &mod_infos,
                                &mut refs,
                            );
                        }
                        for mem in &tr.members {
                            match &mem.kind {
                                ast::ItemKind::Function(f) => {
                                    collect_fn_sig_targets(
                                        mi,
                                        f,
                                        modules,
                                        &path_to_mod,
                                        &mod_infos,
                                        &mut refs,
                                    );
                                }
                                ast::ItemKind::TypeAlias(ta) => {
                                    for b in &ta.bounds {
                                        collect_type_ref_targets(
                                            mi,
                                            b,
                                            modules,
                                            &path_to_mod,
                                            &mod_infos,
                                            &mut refs,
                                        );
                                    }
                                    if let Some(v) = &ta.value {
                                        collect_type_ref_targets(
                                            mi,
                                            v,
                                            modules,
                                            &path_to_mod,
                                            &mod_infos,
                                            &mut refs,
                                        );
                                    }
                                }
                                ast::ItemKind::Const(c) => {
                                    if let Some(t) = &c.ty {
                                        collect_type_ref_targets(
                                            mi,
                                            t,
                                            modules,
                                            &path_to_mod,
                                            &mod_infos,
                                            &mut refs,
                                        );
                                    }
                                }
                                ast::ItemKind::Import(_)
                                | ast::ItemKind::Aggregate(_)
                                | ast::ItemKind::Enum(_)
                                | ast::ItemKind::Trait(_)
                                | ast::ItemKind::Impl(_)
                                | ast::ItemKind::Extern { .. }
                                | ast::ItemKind::Meta(_) => {}
                            }
                        }
                        item_refs.insert((mi, tr.name.clone()), refs);
                    }
                    ast::ItemKind::TypeAlias(ta) => {
                        let mut refs = Vec::new();
                        collect_generic_param_targets(
                            mi,
                            &ta.generics,
                            modules,
                            &path_to_mod,
                            &mod_infos,
                            &mut refs,
                        );
                        for b in &ta.bounds {
                            collect_type_ref_targets(
                                mi,
                                b,
                                modules,
                                &path_to_mod,
                                &mod_infos,
                                &mut refs,
                            );
                        }
                        if let Some(v) = &ta.value {
                            collect_type_ref_targets(
                                mi,
                                v,
                                modules,
                                &path_to_mod,
                                &mod_infos,
                                &mut refs,
                            );
                        }
                        item_refs.insert((mi, ta.name.clone()), refs);
                    }
                    ast::ItemKind::Const(c) => {
                        let mut refs = Vec::new();
                        if let Some(t) = &c.ty {
                            collect_type_ref_targets(
                                mi,
                                t,
                                modules,
                                &path_to_mod,
                                &mod_infos,
                                &mut refs,
                            );
                        }
                        item_refs.insert((mi, c.name.clone()), refs);
                    }
                    ast::ItemKind::Import(_) | ast::ItemKind::Impl(_) | ast::ItemKind::Meta(_) => {}
                }
            }
        }
        let dep_graph = ItemDepGraph {
            item_refs,
            type_impl_refs,
        };

        // 4. Compute each module's fine-grained coherence fingerprint via direct AST scan
        //    + BFS closure over reachable items.
        let mut module_coherence_fps = Vec::with_capacity(mod_count);
        for (mi, m) in modules.iter().enumerate() {
            let mut direct_targets: Vec<ItemTarget> = Vec::new();
            let mut ref_members: BTreeSet<String> = BTreeSet::new();
            scan_module_ast_refs(
                mi,
                m.ast,
                modules,
                &path_to_mod,
                &mod_infos,
                &mut direct_targets,
                &mut ref_members,
            );

            let mut visited_targets: HashSet<ItemTarget> = HashSet::new();
            let mut ref_traits: BTreeSet<CanonKey> = BTreeSet::new();
            let mut ref_types: BTreeSet<CanonKey> = BTreeSet::new();
            let mut queue: Vec<ItemTarget> = direct_targets;

            while let Some(tgt) = queue.pop() {
                if !visited_targets.insert(tgt.clone()) {
                    continue;
                }
                match tgt {
                    ItemTarget::Builtin(name) => {
                        let k = CanonKey::builtin(&name);
                        if trait_buckets.contains_key(&k) {
                            ref_traits.insert(k.clone());
                        }
                        if type_buckets.contains_key(&k) {
                            ref_types.insert(k.clone());
                        }
                        if let Some(impls) = dep_graph.type_impl_refs.get(&k) {
                            for (tr_opt, mname_opt, extra_refs) in impls {
                                let relevant = mname_opt
                                    .as_ref()
                                    .is_none_or(|mn| ref_members.contains(mn))
                                    || tr_opt.as_ref().is_some_and(|tk| ref_traits.contains(tk));
                                if relevant {
                                    if let Some(tk) = tr_opt {
                                        ref_traits.insert(tk.clone());
                                        if let Some(&tr_mi) = path_to_mod.get(tk.mod_path.as_str())
                                        {
                                            let tr_tgt = ItemTarget::Local(tr_mi, tk.name.clone());
                                            if !visited_targets.contains(&tr_tgt) {
                                                queue.push(tr_tgt);
                                            }
                                        }
                                    }
                                    for r in extra_refs {
                                        if !visited_targets.contains(r) {
                                            queue.push(r.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ItemTarget::Local(tmod, name) => {
                        let canon = CanonKey::new(modules[tmod].path.as_str(), name.as_str());
                        if mod_infos[tmod].defined_traits.contains(name.as_str())
                            || trait_buckets.contains_key(&canon)
                        {
                            ref_traits.insert(canon.clone());
                        }
                        if mod_infos[tmod].defined_types.contains(name.as_str())
                            || type_buckets.contains_key(&canon)
                        {
                            ref_types.insert(canon.clone());
                        }
                        if let Some(children) = dep_graph.item_refs.get(&(tmod, name.clone())) {
                            for child in children {
                                if !visited_targets.contains(child) {
                                    queue.push(child.clone());
                                }
                            }
                        }
                        if let Some(impls) = dep_graph.type_impl_refs.get(&canon) {
                            for (tr_opt, mname_opt, extra_refs) in impls {
                                let relevant = mname_opt
                                    .as_ref()
                                    .is_none_or(|mn| ref_members.contains(mn))
                                    || tr_opt.as_ref().is_some_and(|tk| ref_traits.contains(tk));
                                if relevant {
                                    if let Some(tk) = tr_opt {
                                        ref_traits.insert(tk.clone());
                                        if let Some(&tr_mi) = path_to_mod.get(tk.mod_path.as_str())
                                        {
                                            let tr_tgt = ItemTarget::Local(tr_mi, tk.name.clone());
                                            if !visited_targets.contains(&tr_tgt) {
                                                queue.push(tr_tgt);
                                            }
                                        }
                                    }
                                    for r in extra_refs {
                                        if !visited_targets.contains(r) {
                                            queue.push(r.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let mut hc = FingerprintBuilder::new();
            hc.update(b"zil-mod-coherence-v3\0");
            hc.update(&global_fallback_fp.0);

            // Hash ONLY the trait buckets referenced by this module.
            let mut matched_traits = Vec::new();
            for tk in &ref_traits {
                if let Some(&bfp) = trait_buckets.get(tk) {
                    matched_traits.push((tk, bfp));
                }
            }
            hc.update(&(matched_traits.len() as u64).to_le_bytes());
            for (tk, bfp) in matched_traits {
                hash_str(&mut hc, &tk.mod_path);
                hash_str(&mut hc, &tk.name);
                hc.update(&bfp.0);
            }

            // Hash ONLY the type buckets referenced by this module.
            let mut matched_types = Vec::new();
            for tyk in &ref_types {
                if let Some(&bfp) = type_buckets.get(tyk) {
                    matched_types.push((tyk, bfp));
                }
            }
            hc.update(&(matched_types.len() as u64).to_le_bytes());
            for (tyk, bfp) in matched_types {
                hash_str(&mut hc, &tyk.mod_path);
                hash_str(&mut hc, &tyk.name);
                hc.update(&bfp.0);
            }

            // Hash ONLY the blanket-member buckets matching member names used by this module.
            let mut matched_blankets = Vec::new();
            for mn in &ref_members {
                if let Some(&bfp) = blanket_member_buckets.get(mn) {
                    matched_blankets.push((mn, bfp));
                }
            }
            hc.update(&(matched_blankets.len() as u64).to_le_bytes());
            for (mn, bfp) in matched_blankets {
                hash_str(&mut hc, mn);
                hc.update(&bfp.0);
            }

            module_coherence_fps.push(hc.digest());
        }

        Self {
            empty_mod_coherence_fp,
            has_any_bucket: true,
            module_coherence_fps,
        }
    }
}

fn resolve_path_to_target(
    mod_idx: usize,
    path: &[String],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
) -> Option<ItemTarget> {
    if path.is_empty() {
        return None;
    }
    if path.len() == 1 {
        let name = path[0].as_str();
        if mod_infos[mod_idx].defined_types.contains(name)
            || mod_infos[mod_idx].defined_traits.contains(name)
        {
            return Some(ItemTarget::Local(mod_idx, name.to_string()));
        }
        if is_builtin_type_or_trait(name) {
            return Some(ItemTarget::Builtin(name.to_string()));
        }
        return Some(ItemTarget::Local(mod_idx, name.to_string()));
    }
    let head = path[0].as_str();
    let tail = path.last()?.as_str();
    if let Some(&tgt_mod) = mod_infos[mod_idx].import_aliases.get(head) {
        return Some(ItemTarget::Local(tgt_mod, tail.to_string()));
    }
    if path.len() >= 2 {
        let prefix = path[..path.len() - 1].join(".");
        if let Some(&tgt_mod) = path_to_mod.get(prefix.as_str()) {
            return Some(ItemTarget::Local(tgt_mod, tail.to_string()));
        }
    }
    None
}

fn resolve_trait_key(
    mod_idx: usize,
    trait_ty: &ast::TypeRef,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
) -> Option<(CanonKey, Option<usize>)> {
    let path = match &trait_ty.kind {
        ast::TypeKind::Named { path, .. } | ast::TypeKind::Dyn { path, .. } => path.as_slice(),
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => {
            return resolve_trait_key(mod_idx, inner, modules, path_to_mod, mod_infos);
        }
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => return None,
    };
    match resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos)? {
        ItemTarget::Local(tmod, name) => {
            Some((CanonKey::new(modules[tmod].path.as_str(), name), Some(tmod)))
        }
        ItemTarget::Builtin(name) => Some((CanonKey::builtin(&name), None)),
    }
}

/// Resolves an `impl` target type to a concrete nominal/builtin [`CanonKey`],
/// returning `None` for blanket targets (`impl<U> Trait for U`, refs, tuples, etc.).
fn resolve_impl_target_key(
    mod_idx: usize,
    ty: &ast::TypeRef,
    impl_type_params: &[&str],
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    depth: u32,
) -> Option<CanonKey> {
    if depth > 16 {
        return None;
    }
    match &ty.kind {
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => resolve_impl_target_key(
            mod_idx,
            inner,
            impl_type_params,
            modules,
            path_to_mod,
            mod_infos,
            depth + 1,
        ),
        ast::TypeKind::Named { path, .. } => {
            if path.len() == 1 && impl_type_params.contains(&path[0].as_str()) {
                // Bare generic parameter `U` -> blanket impl!
                return None;
            }
            match resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos)? {
                ItemTarget::Local(tmod, name) => {
                    if let Some(&rhs) = mod_infos[tmod].type_aliases.get(name.as_str()) {
                        return resolve_impl_target_key(
                            tmod,
                            rhs,
                            &[],
                            modules,
                            path_to_mod,
                            mod_infos,
                            depth + 1,
                        );
                    }
                    Some(CanonKey::new(modules[tmod].path.as_str(), name))
                }
                ItemTarget::Builtin(name) => Some(CanonKey::builtin(&name)),
            }
        }
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

fn collect_generic_param_targets(
    mod_idx: usize,
    gs: &[ast::GenericParam],
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out: &mut Vec<ItemTarget>,
) {
    for g in gs {
        match &g.kind {
            ast::GenericParamKind::Type(bs) => {
                for b in bs {
                    collect_type_ref_targets(mod_idx, b, modules, path_to_mod, mod_infos, out);
                }
            }
            ast::GenericParamKind::Const(t) => {
                collect_type_ref_targets(mod_idx, t, modules, path_to_mod, mod_infos, out);
            }
            ast::GenericParamKind::Scope => {}
        }
    }
}

fn collect_bound_clause_targets(
    mod_idx: usize,
    clauses: &[ast::BoundClause],
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out: &mut Vec<ItemTarget>,
) {
    for c in clauses {
        match &c.subject {
            ast::BoundSubject::Type(t) => {
                collect_type_ref_targets(mod_idx, t, modules, path_to_mod, mod_infos, out);
            }
            ast::BoundSubject::Scope(_) => {}
        }
        for b in &c.bounds {
            collect_type_ref_targets(mod_idx, b, modules, path_to_mod, mod_infos, out);
        }
    }
}

fn collect_fn_sig_targets(
    mod_idx: usize,
    f: &ast::Function,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out: &mut Vec<ItemTarget>,
) {
    collect_generic_param_targets(mod_idx, &f.generics, modules, path_to_mod, mod_infos, out);
    for p in &f.params {
        collect_type_ref_targets(mod_idx, &p.ty, modules, path_to_mod, mod_infos, out);
    }
    if let Some(rt) = &f.return_type {
        collect_type_ref_targets(mod_idx, rt, modules, path_to_mod, mod_infos, out);
    }
    collect_bound_clause_targets(
        mod_idx,
        &f.where_clause,
        modules,
        path_to_mod,
        mod_infos,
        out,
    );
}

fn collect_generic_arg_targets(
    mod_idx: usize,
    arg: &ast::GenericArg,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out: &mut Vec<ItemTarget>,
) {
    match arg {
        ast::GenericArg::Type(t) => {
            collect_type_ref_targets(mod_idx, t, modules, path_to_mod, mod_infos, out);
        }
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => {
                collect_type_ref_targets(mod_idx, value, modules, path_to_mod, mod_infos, out);
            }
            ast::DynBindingKind::Constant { ty, .. } => {
                collect_type_ref_targets(mod_idx, ty, modules, path_to_mod, mod_infos, out);
            }
            ast::DynBindingKind::Method { arguments, .. } => {
                for a in arguments {
                    collect_generic_arg_targets(mod_idx, a, modules, path_to_mod, mod_infos, out);
                }
            }
        },
        ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => {}
    }
}

fn collect_type_ref_targets(
    mod_idx: usize,
    ty: &ast::TypeRef,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out: &mut Vec<ItemTarget>,
) {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            if let Some(t) = resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos) {
                out.push(t);
            }
            for a in args {
                collect_generic_arg_targets(mod_idx, a, modules, path_to_mod, mod_infos, out);
            }
        }
        ast::TypeKind::Dyn {
            path,
            args,
            bindings,
        } => {
            if let Some(t) = resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos) {
                out.push(t);
            }
            for a in args {
                collect_generic_arg_targets(mod_idx, a, modules, path_to_mod, mod_infos, out);
            }
            for b in bindings {
                match &b.kind {
                    ast::DynBindingKind::Type { value, .. } => {
                        collect_type_ref_targets(
                            mod_idx,
                            value,
                            modules,
                            path_to_mod,
                            mod_infos,
                            out,
                        );
                    }
                    ast::DynBindingKind::Constant { ty, .. } => {
                        collect_type_ref_targets(mod_idx, ty, modules, path_to_mod, mod_infos, out);
                    }
                    ast::DynBindingKind::Method { arguments, .. } => {
                        for a in arguments {
                            collect_generic_arg_targets(
                                mod_idx,
                                a,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out,
                            );
                        }
                    }
                }
            }
        }
        ast::TypeKind::Ref { ty: inner, .. }
        | ast::TypeKind::ScopePtr { ty: inner, .. }
        | ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Optional { ty: inner }
        | ast::TypeKind::Array { element: inner, .. }
        | ast::TypeKind::ForScope { ty: inner, .. } => {
            collect_type_ref_targets(mod_idx, inner, modules, path_to_mod, mod_infos, out);
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            for t in ts {
                collect_type_ref_targets(mod_idx, t, modules, path_to_mod, mod_infos, out);
            }
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_type_ref_targets(mod_idx, ok, modules, path_to_mod, mod_infos, out);
            collect_type_ref_targets(mod_idx, err, modules, path_to_mod, mod_infos, out);
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            for p in params {
                collect_type_ref_targets(mod_idx, p, modules, path_to_mod, mod_infos, out);
            }
            collect_type_ref_targets(mod_idx, result, modules, path_to_mod, mod_infos, out);
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

fn scan_module_ast_refs(
    mod_idx: usize,
    ast_mod: &ast::Module,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    for item in &ast_mod.items {
        scan_item_refs(
            mod_idx,
            item,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        );
    }
}

fn scan_item_refs(
    mod_idx: usize,
    item: &ast::Item,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    match &item.kind {
        ast::ItemKind::Function(f) => {
            out_targets.push(ItemTarget::Local(mod_idx, f.name.clone()));
            scan_fn_refs(
                mod_idx,
                f,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ItemKind::Aggregate(agg) => {
            out_targets.push(ItemTarget::Local(mod_idx, agg.name.clone()));
            for f in &agg.fields {
                if let Some(def) = &f.default {
                    scan_expr_refs(
                        mod_idx,
                        def,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    );
                }
            }
            for m in &agg.methods {
                scan_item_refs(
                    mod_idx,
                    m,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ItemKind::Enum(en) => {
            out_targets.push(ItemTarget::Local(mod_idx, en.name.clone()));
        }
        ast::ItemKind::Trait(tr) => {
            out_targets.push(ItemTarget::Local(mod_idx, tr.name.clone()));
            for m in &tr.members {
                scan_item_refs(
                    mod_idx,
                    m,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ItemKind::Impl(imp) => {
            collect_generic_param_targets(
                mod_idx,
                &imp.generics,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
            );
            if let Some(tt) = &imp.trait_type {
                collect_type_ref_targets(mod_idx, tt, modules, path_to_mod, mod_infos, out_targets);
            }
            collect_type_ref_targets(
                mod_idx,
                &imp.target,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
            );
            collect_bound_clause_targets(
                mod_idx,
                &imp.where_clause,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
            );
            for m in &imp.members {
                scan_item_refs(
                    mod_idx,
                    m,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ItemKind::TypeAlias(ta) => {
            out_targets.push(ItemTarget::Local(mod_idx, ta.name.clone()));
        }
        ast::ItemKind::Const(c) => {
            out_targets.push(ItemTarget::Local(mod_idx, c.name.clone()));
            if let Some(v) = &c.value {
                scan_expr_refs(
                    mod_idx,
                    v,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ItemKind::Extern { function, .. } => {
            out_targets.push(ItemTarget::Local(mod_idx, function.name.clone()));
        }
        ast::ItemKind::Import(_) | ast::ItemKind::Meta(_) => {}
    }
}

fn scan_fn_refs(
    mod_idx: usize,
    f: &ast::Function,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    collect_fn_sig_targets(mod_idx, f, modules, path_to_mod, mod_infos, out_targets);
    match &f.body {
        ast::FunctionBody::Block(b) => {
            scan_block_refs(
                mod_idx,
                b,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::FunctionBody::Expression(e) => {
            scan_expr_refs(
                mod_idx,
                e,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::FunctionBody::Declaration => {}
    }
}

fn scan_block_refs(
    mod_idx: usize,
    block: &ast::Block,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    for stmt in &block.statements {
        scan_stmt_refs(
            mod_idx,
            stmt,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        );
    }
}

fn scan_stmt_refs(
    mod_idx: usize,
    stmt: &ast::Stmt,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    match &stmt.kind {
        ast::StmtKind::Binding {
            pattern, ty, value, ..
        } => {
            scan_pattern_refs(mod_idx, pattern, path_to_mod, mod_infos, out_targets);
            if let Some(t) = ty {
                collect_type_ref_targets(mod_idx, t, modules, path_to_mod, mod_infos, out_targets);
            }
            scan_expr_refs(
                mod_idx,
                value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::Return(opt) => {
            if let Some(e) = opt {
                scan_expr_refs(
                    mod_idx,
                    e,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::StmtKind::Yield(e) | ast::StmtKind::Expression(e) => {
            scan_expr_refs(
                mod_idx,
                e,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::Defer(b)
        | ast::StmtKind::Loop { body: b, .. }
        | ast::StmtKind::Unsafe(b) => {
            scan_block_refs(
                mod_idx,
                b,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            scan_cond_refs(
                mod_idx,
                condition,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_block_refs(
                mod_idx,
                then_body,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            if let Some(eb) = else_body {
                match eb {
                    ast::ElseBranch::Block(b) => scan_block_refs(
                        mod_idx,
                        b,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    ),
                    ast::ElseBranch::If(s) => scan_stmt_refs(
                        mod_idx,
                        s,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    ),
                }
            }
        }
        ast::StmtKind::While {
            condition, body, ..
        } => {
            scan_cond_refs(
                mod_idx,
                condition,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_block_refs(
                mod_idx,
                body,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            // `for` loops implicitly query `std.iter.Iterator::next` and `std.iter.Close::close`.
            if let Some(&iter_mod) = path_to_mod.get("std.iter") {
                out_targets.push(ItemTarget::Local(iter_mod, "Iterator".to_string()));
                out_targets.push(ItemTarget::Local(iter_mod, "Close".to_string()));
            }
            out_members.insert("next".to_string());
            out_members.insert("close".to_string());
            scan_pattern_refs(mod_idx, pattern, path_to_mod, mod_infos, out_targets);
            scan_expr_refs(
                mod_idx,
                iterable,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_block_refs(
                mod_idx,
                body,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::XorAssign { target, value }
        | ast::StmtKind::CoalesceAssign { target, value } => {
            scan_expr_refs(
                mod_idx,
                target,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_expr_refs(
                mod_idx,
                value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
    }
}

fn scan_cond_refs(
    mod_idx: usize,
    cond: &ast::Condition,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    match cond {
        ast::Condition::Expression(e) => scan_expr_refs(
            mod_idx,
            e,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        ),
        ast::Condition::Let { pattern, value } => {
            scan_pattern_refs(mod_idx, pattern, path_to_mod, mod_infos, out_targets);
            scan_expr_refs(
                mod_idx,
                value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
    }
}

fn scan_pattern_refs(
    mod_idx: usize,
    pat: &ast::Pattern,
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
) {
    match &pat.kind {
        ast::PatternKind::Constructor { path, arguments } => {
            if let Some(t) = resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos) {
                out_targets.push(t);
            }
            if path.len() >= 2
                && let Some(t) =
                    resolve_path_to_target(mod_idx, &path[..path.len() - 1], path_to_mod, mod_infos)
            {
                out_targets.push(t);
            }
            for a in arguments {
                scan_pattern_refs(mod_idx, a, path_to_mod, mod_infos, out_targets);
            }
        }
        ast::PatternKind::RecordConstructor { path, fields, .. } => {
            if let Some(t) = resolve_path_to_target(mod_idx, path, path_to_mod, mod_infos) {
                out_targets.push(t);
            }
            if path.len() >= 2
                && let Some(t) =
                    resolve_path_to_target(mod_idx, &path[..path.len() - 1], path_to_mod, mod_infos)
            {
                out_targets.push(t);
            }
            for f in fields {
                scan_pattern_refs(mod_idx, &f.pattern, path_to_mod, mod_infos, out_targets);
            }
        }
        ast::PatternKind::BindRef { pattern, .. }
        | ast::PatternKind::BindSome { pattern }
        | ast::PatternKind::Deref { pattern, .. }
        | ast::PatternKind::ErrorArm { pattern, .. } => {
            scan_pattern_refs(mod_idx, pattern, path_to_mod, mod_infos, out_targets);
        }
        ast::PatternKind::Tuple(ps) => {
            for p in ps {
                scan_pattern_refs(mod_idx, p, path_to_mod, mod_infos, out_targets);
            }
        }
        ast::PatternKind::Name(_) | ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
    }
}

fn scan_arrow_refs(
    mod_idx: usize,
    body: &ast::ArrowBody,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    match body {
        ast::ArrowBody::Expression(e) => scan_expr_refs(
            mod_idx,
            e,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        ),
        ast::ArrowBody::Block(b) => scan_block_refs(
            mod_idx,
            b,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        ),
        ast::ArrowBody::ValueBlock { block, tail, .. } => {
            scan_block_refs(
                mod_idx,
                block,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_expr_refs(
                mod_idx,
                tail,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
    }
}

fn scan_expr_refs(
    mod_idx: usize,
    e: &ast::Expr,
    modules: &[ModuleInput<'_>],
    path_to_mod: &HashMap<&str, usize>,
    mod_infos: &[ModuleCoherenceInfo<'_>],
    out_targets: &mut Vec<ItemTarget>,
    out_members: &mut BTreeSet<String>,
) {
    match &e.kind {
        ast::ExprKind::Literal(lit) => match lit {
            ast::Literal::Integer(_) => {
                out_targets.push(ItemTarget::Builtin("i32".to_string()));
                out_targets.push(ItemTarget::Builtin("i64".to_string()));
                out_targets.push(ItemTarget::Builtin("usize".to_string()));
            }
            ast::Literal::Float(_) => {
                out_targets.push(ItemTarget::Builtin("f64".to_string()));
                out_targets.push(ItemTarget::Builtin("f32".to_string()));
            }
            ast::Literal::String(_) => {
                out_targets.push(ItemTarget::Builtin("str".to_string()));
            }
            ast::Literal::Char(_) => {
                out_targets.push(ItemTarget::Builtin("char".to_string()));
            }
            ast::Literal::Bool(_) => {
                out_targets.push(ItemTarget::Builtin("bool".to_string()));
            }
        },
        ast::ExprKind::Name(n) => {
            if mod_infos[mod_idx].defined_types.contains(n.as_str())
                || mod_infos[mod_idx].defined_traits.contains(n.as_str())
            {
                out_targets.push(ItemTarget::Local(mod_idx, n.clone()));
            } else if is_builtin_type_or_trait(n) {
                out_targets.push(ItemTarget::Builtin(n.clone()));
            }
        }
        ast::ExprKind::ReceiverMember(m) => {
            out_members.insert(m.clone());
        }
        ast::ExprKind::Member { object, member } => {
            let mname = match member {
                ast::MemberName::Name(s) => Some(s.as_str()),
                ast::MemberName::Constrained { name, owner } => {
                    collect_type_ref_targets(
                        mod_idx,
                        owner,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                    );
                    Some(name.as_str())
                }
                ast::MemberName::TupleIndex(_) => None,
            };
            if let Some(mn) = mname {
                out_members.insert(mn.to_string());
                if let ast::ExprKind::Name(alias) = &object.kind
                    && let Some(&tgt_mod) = mod_infos[mod_idx].import_aliases.get(alias.as_str())
                {
                    out_targets.push(ItemTarget::Local(tgt_mod, mn.to_string()));
                }
            }
            scan_expr_refs(
                mod_idx,
                object,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ExprKind::Ascribed { ty, value } => {
            collect_type_ref_targets(mod_idx, ty, modules, path_to_mod, mod_infos, out_targets);
            scan_expr_refs(
                mod_idx,
                value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ExprKind::TypeApply { callee, arguments } => {
            scan_expr_refs(
                mod_idx,
                callee,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            for a in arguments {
                collect_generic_arg_targets(
                    mod_idx,
                    a,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                );
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            scan_expr_refs(
                mod_idx,
                expr,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            for step in postfix {
                match step {
                    ast::ChainStep::Member { member, .. } => match member {
                        ast::MemberName::Name(s) => {
                            out_members.insert(s.clone());
                        }
                        ast::MemberName::Constrained { name, owner } => {
                            out_members.insert(name.clone());
                            collect_type_ref_targets(
                                mod_idx,
                                owner,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out_targets,
                            );
                        }
                        ast::MemberName::TupleIndex(_) => {}
                    },
                    ast::ChainStep::Index { index, .. } => scan_expr_refs(
                        mod_idx,
                        index,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    ),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            scan_expr_refs(
                                mod_idx,
                                s,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out_targets,
                                out_members,
                            );
                        }
                        if let Some(e) = end {
                            scan_expr_refs(
                                mod_idx,
                                e,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out_targets,
                                out_members,
                            );
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            scan_expr_refs(
                                mod_idx,
                                &a.value,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out_targets,
                                out_members,
                            );
                        }
                    }
                    ast::ChainStep::TypeApply { arguments, .. } => {
                        for a in arguments {
                            collect_generic_arg_targets(
                                mod_idx,
                                a,
                                modules,
                                path_to_mod,
                                mod_infos,
                                out_targets,
                            );
                        }
                    }
                    ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
        }
        ast::ExprKind::Group(x)
        | ast::ExprKind::Not { expr: x }
        | ast::ExprKind::Neg { expr: x }
        | ast::ExprKind::Borrow { expr: x, .. }
        | ast::ExprKind::Deref { expr: x }
        | ast::ExprKind::Place { expr: x, .. }
        | ast::ExprKind::AddrOf { expr: x, .. }
        | ast::ExprKind::Propagate { expr: x } => scan_expr_refs(
            mod_idx,
            x,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        ),
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => {
            scan_expr_refs(
                mod_idx,
                left,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_expr_refs(
                mod_idx,
                right,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ExprKind::Slice { object, start, end } => {
            scan_expr_refs(
                mod_idx,
                object,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            if let Some(s) = start {
                scan_expr_refs(
                    mod_idx,
                    s,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
            if let Some(e) = end {
                scan_expr_refs(
                    mod_idx,
                    e,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            scan_expr_refs(
                mod_idx,
                callee,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            for a in arguments {
                scan_expr_refs(
                    mod_idx,
                    &a.value,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
            for x in es {
                scan_expr_refs(
                    mod_idx,
                    x,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                scan_expr_refs(
                    mod_idx,
                    t,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
            if let Some(b) = base {
                scan_expr_refs(
                    mod_idx,
                    b,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
            for f in fields {
                out_members.insert(f.name.clone());
                if let Some(v) = &f.value {
                    scan_expr_refs(
                        mod_idx,
                        v,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    );
                }
            }
        }
        ast::ExprKind::Closure {
            params,
            return_type,
            body,
            ..
        } => {
            for p in params {
                if let Some(t) = &p.ty {
                    collect_type_ref_targets(
                        mod_idx,
                        t,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                    );
                }
            }
            if let Some(rt) = return_type {
                collect_type_ref_targets(mod_idx, rt, modules, path_to_mod, mod_infos, out_targets);
            }
            scan_arrow_refs(
                mod_idx,
                body,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            scan_expr_refs(
                mod_idx,
                condition,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_expr_refs(
                mod_idx,
                then_value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            scan_expr_refs(
                mod_idx,
                else_value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
        }
        ast::ExprKind::Match { value, arms } => {
            scan_expr_refs(
                mod_idx,
                value,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            );
            for a in arms {
                scan_pattern_refs(mod_idx, &a.pattern, path_to_mod, mod_infos, out_targets);
                if let Some(g) = &a.guard {
                    scan_expr_refs(
                        mod_idx,
                        g,
                        modules,
                        path_to_mod,
                        mod_infos,
                        out_targets,
                        out_members,
                    );
                }
                scan_arrow_refs(
                    mod_idx,
                    &a.body,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Merge { body, .. }
        | ast::ExprKind::SyncBlock { block: body }
        | ast::ExprKind::SerialBlock { body, .. }
        | ast::ExprKind::Block { block: body, .. }
        | ast::ExprKind::MetaBlock(body) => scan_block_refs(
            mod_idx,
            body,
            modules,
            path_to_mod,
            mod_infos,
            out_targets,
            out_members,
        ),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => scan_expr_refs(
                mod_idx,
                ex,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            ),
            ast::GoBody::Block(b) => scan_block_refs(
                mod_idx,
                b,
                modules,
                path_to_mod,
                mod_infos,
                out_targets,
                out_members,
            ),
        },
        ast::ExprKind::Select { arms } => {
            for a in arms {
                scan_pattern_refs(mod_idx, &a.pattern, path_to_mod, mod_infos, out_targets);
                scan_expr_refs(
                    mod_idx,
                    &a.candidate,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
                scan_arrow_refs(
                    mod_idx,
                    &a.handler,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Return(opt) => {
            if let Some(x) = opt {
                scan_expr_refs(
                    mod_idx,
                    x,
                    modules,
                    path_to_mod,
                    mod_infos,
                    out_targets,
                    out_members,
                );
            }
        }
        ast::ExprKind::Break(_)
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}
