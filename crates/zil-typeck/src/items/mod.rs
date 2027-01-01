//! resolve + collect: the item table of a single- or multi-module program
//! and the semantic form of every declaration.
//!
//! Declarations become templates over their own type parameters
//! (`TyData::Param`). Field identity is "declaration + variant + ordinal";
//! names are kept for diagnostics and source resolution only.

use crate::ModuleInput;
use crate::diag;
use crate::thir::{FnRef, ForeignRef};
use crate::ty::{AdtRef, OpaqueKind, ScopeAddrSpec, TraitRef, Ty, TyData, Types};
use std::collections::{HashMap, HashSet};
use zil_base::{Diagnostic, Span};
use zil_ir::body::{AdtKind, ClosureKind, FloatTy, IntTy, ScopeAddr};
use zil_syntax::ast;

/// Context describing what bare `@` (and `self` inside a `struct @S`) binds to
/// while resolving type expressions.
#[derive(Clone, Copy, Debug)]
pub struct BareScopeDefault {
    pub scope: Option<u32>,
    pub addr: ScopeAddrSpec,
}

/// Optional local-scope lookup passed from expression type-checking when
/// resolving type annotations like `Node@blk` or `Node@g`.
#[derive(Clone, Debug)]
pub struct LocalScopeBinding {
    pub name: String,
    pub region: Option<u32>,
    pub addr: ScopeAddrSpec,
}

/// Synthetic final field name appended to every `struct @S` ADT to hold its
/// backing `OpaqueKind::ScopeArena(addr)` slot storage.
pub const SCOPE_ARENA_FIELD_NAME: &str = "__scope_arena";

/// Prelude `AdtRef` for `enum MutexCreateError { Allocation }`.
pub const MUTEX_CREATE_ERROR_ADT: AdtRef = AdtRef(2);

/// Prelude `AdtRef` for `struct AllocError<T> { pub value: T }`.
pub const ALLOC_ERROR_ADT: AdtRef = AdtRef(4);

pub fn ast_scope_addr_to_ir(addr: ast::ScopeAddr) -> ScopeAddr {
    match addr {
        ast::ScopeAddr::Native => ScopeAddr::Native,
        ast::ScopeAddr::U32 => ScopeAddr::U32,
        ast::ScopeAddr::U16 => ScopeAddr::U16,
    }
}

pub(crate) mod decls;
mod generics;
mod impls;
mod resolve_ty;

use decls::*;
use generics::*;
use impls::*;
use resolve_ty::*;
pub use resolve_ty::{resolve_type, resolve_type_in_body};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModIdx(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConstRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemRef {
    Fn(FnRef),
    Adt(AdtRef),
    Foreign(ForeignRef),
    Trait(TraitRef),
    TypeAlias(ModIdx, u32),
    Const(ConstRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnRoleSpec {
    Normal,
    Drop(AdtRef),
    Abandon(AdtRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraitBound {
    pub trait_ref: TraitRef,
    pub trait_args: Vec<Ty>,
    /// Associated type equality bindings, e.g. `Item = i64` in `Container<Item = i64>`.
    pub assoc_bindings: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub struct GenericInfo {
    pub name: String,
    /// Declared `Copy` bound.
    pub copy: bool,
    /// Declared `?Linear` relaxed bound (allows linear type arguments; `zil_scope.md §5.1`).
    pub maybe_linear: bool,
    /// Declared `Send` bound.
    pub send: bool,
    /// Declared `Share` bound.
    pub share: bool,
    /// Declared user trait bounds.
    pub traits: Vec<TraitBound>,
    /// Declared `Fn`/`FnMut`/`FnOnce` bound: `(kind, params, result)`.
    pub callable: Option<(ClosureKind, Vec<Ty>, Ty)>,
    /// If `Some(ty)`, this is a `const` generic parameter of integer type `ty`.
    pub const_ty: Option<Ty>,
}

#[derive(Clone, Debug)]
pub struct TraitMethodDecl<'a> {
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub region_params: Vec<String>,
    pub params: Vec<Ty>,
    pub result: Ty,
    pub sync_only: bool,
    pub requires_trust: bool,
    pub scope_contracts: Vec<zil_ir::body::DynScopeContract>,
    pub must_use: Option<Option<String>>,
    pub default_ast: Option<&'a ast::Function>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TraitDecl<'a> {
    pub module: ModIdx,
    pub name: String,
    pub generics: Vec<GenericInfo>,
    pub region_params: Vec<String>,
    pub supertraits: Vec<TraitBound>,
    pub assoc_types: Vec<String>,
    pub methods: Vec<TraitMethodDecl<'a>>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TraitImplDecl {
    pub trait_ref: TraitRef,
    pub impl_region_count: usize,
    pub trait_region_args: Vec<Option<u32>>,
    pub generics: Vec<GenericInfo>,
    pub where_bounds: Vec<(Ty, TraitBound)>,
    pub trait_args: Vec<Ty>,
    pub target: Ty,
    pub assoc_types: Vec<(String, Ty)>,
    pub methods: Vec<(String, FnRef)>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct InherentMethodDecl {
    pub name: String,
    pub fn_ref: FnRef,
    pub public: bool,
    pub has_self: bool,
    pub impl_generic_count: usize,
    pub module: ModIdx,
}

#[derive(Clone, Debug)]
pub struct InherentImplDecl {
    pub generics: Vec<GenericInfo>,
    pub target: Ty,
    pub methods: Vec<InherentMethodDecl>,
}

#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub mutable: bool,
    pub name: String,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnDecl<'a> {
    pub module: ModIdx,
    /// Canonical qualified name (or bare name for an unnamed root module).
    pub name: String,
    pub generics: Vec<GenericInfo>,
    /// Number of explicitly written `<T, ...>` generic params (prefix of `generics`,
    /// before anonymous `#Trait` parameter generics appended at the tail).
    pub explicit_generic_count: usize,
    pub region_params: Vec<String>,
    pub params: Vec<ParamInfo>,
    pub result: Ty,
    /// Declared bounds for a non-callable return-position `#Trait` (`TyData::OpaqueReturn`).
    pub opaque_return_bounds: Option<GenericInfo>,
    pub self_ty: Option<Ty>,
    pub role: FnRoleSpec,
    pub resume_mode: zil_ir::body::ResumeMode,
    pub state_contracts: Vec<zil_ir::body::StateContractClause>,
    /// Whether the function declares `with trust` (callers must invoke inside `trust { ... }`).
    pub requires_trust: bool,
    /// Whether the function declares `with sync`.
    pub sync_only: bool,
    /// Unique result-only scope parameter (`fn ring() -> Node@`, `fn chain<@r>(n: i32) -> Node@r?`),
    /// which becomes the default placement scope for the function body (`spec/scope.md §6.2`).
    pub result_scope_param: Option<u32>,
    /// Scope parameter indices that require a hidden `&mut ScopeArena` argument because
    /// the function (or a callee it invokes) places slots into them.
    pub placing_scope_params: Vec<u32>,
    /// Scope parameter indices that require a hidden `&mut AsyncTaskScope` argument because
    /// the function (or a callee it invokes) spawns structured tasks into them (`spec/async.md §4.2`).
    pub task_scope_params: Vec<u32>,
    /// Optional `#[must_use]` policy with optional reason string.
    pub must_use: Option<Option<String>>,
    pub ast: &'a ast::Function,
}

#[derive(Clone, Debug)]
pub struct InlineMethodDecl {
    pub name: String,
    pub fn_ref: FnRef,
    pub public: bool,
    pub has_self: bool,
    pub host_generic_count: usize,
}

#[derive(Clone, Debug)]
pub struct ForeignDeclInfo {
    pub name: String,
    pub symbol: String,
    pub params: Vec<Ty>,
    pub noescape_params: Vec<u32>,
    pub callback_role: Option<zil_ir::body::ForeignCallbackRole>,
    pub thread_async_driver_transfer: bool,
    pub result: Ty,
    pub trusted: bool,
    pub requires_trust: bool,
    pub must_use: Option<Option<String>>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariantShape {
    Unit,
    Tuple,
    Record,
}

#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub name: String,
    pub ty: Ty,
    pub default: Option<ast::Expr>,
    pub public: bool,
    pub span: Option<Span>,
    pub self_pool_field: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct VariantDecl {
    pub name: String,
    pub shape: VariantShape,
    pub fields: Vec<FieldDecl>,
}

#[derive(Clone, Debug)]
pub struct AdtDecl {
    pub module: ModIdx,
    pub name: String,
    pub kind: AdtKind,
    pub generics: Vec<String>,
    /// Declared generic parameter bounds (`spec/traits.md §4`), used for restricted Implied Bounds.
    pub generic_bounds: Vec<GenericInfo>,
    /// Per type-generic-parameter flag recording whether `?Linear` was declared (`zil_scope.md §5.1`).
    pub maybe_linear_params: Vec<bool>,
    pub region_params: u32,
    pub variants: Vec<VariantDecl>,
    pub methods: Vec<InlineMethodDecl>,
    pub user_drop: bool,
    /// `true` when `impl Linear for Self` defines `fn abandon(self)` (`zil_scope.md §5.1`).
    pub is_linear: bool,
    /// `true` when `impl !Send for Self {}` opts out of auto `Send` (`zil_scope.md §9`).
    pub not_send: bool,
    /// `true` when `impl !Share for Self {}` opts out of auto `Share` (`zil_scope.md §9`).
    pub not_share: bool,
    /// `Some(addr)` when declared as a scope-owning `struct @S` / `struct @S: u32` / `struct @S: u16`.
    pub scope_addr: Option<ScopeAddr>,
    /// `true` when an ordinary struct/enum carries an implicit scope parameter due to bare `T@` fields.
    pub implicit_scope_param: bool,
    /// Explicit minimum alignment from `#[align(N)]` (validated power of two).
    pub min_align: Option<u32>,
    /// Optional `#[must_use]` policy with optional reason string.
    pub must_use: Option<Option<String>>,
    pub span: Span,
}

impl AdtDecl {
    pub fn variant_named(&self, name: &str) -> Option<u32> {
        self.variants
            .iter()
            .position(|v| v.name == name)
            .map(|i| i as u32)
    }

    pub fn method_named(&self, name: &str) -> Option<&InlineMethodDecl> {
        self.methods.iter().find(|m| m.name == name)
    }

    #[allow(dead_code)]
    pub fn has_scope_arena(&self) -> bool {
        self.scope_addr.is_some()
    }

    /// Number of user-visible fields on `variant` (excludes the synthetic `__scope_arena` field).
    pub fn user_field_count(&self, variant: u32) -> usize {
        let total = self.variants[variant as usize].fields.len();
        if self.scope_addr.is_some() && variant == 0 && total > 0 {
            total - 1
        } else {
            total
        }
    }

    /// Field index of the synthetic `__scope_arena` field on a `struct @S`.
    #[allow(dead_code)]
    pub fn scope_arena_field_idx(&self) -> Option<u32> {
        if self.scope_addr.is_some() && !self.variants.is_empty() {
            let n = self.variants[0].fields.len();
            if n > 0 {
                return Some((n - 1) as u32);
            }
        }
        None
    }
}

#[derive(Default)]
pub struct ModuleScope {
    pub path: String,
    pub names: HashMap<String, ItemRef>,
    pub publics: HashSet<String>,
    pub imports: HashMap<String, ModIdx>,
    /// Written import path (e.g. `"base.lib"`, `"sub.detail"`) -> resolved target module.
    pub import_paths: HashMap<String, ModIdx>,
    /// True when the driver provided explicit resolved imports for this module.
    pub strict_imports: bool,
    pub type_aliases: Vec<(usize, Ty)>,
    pub type_alias_spans: Vec<Span>,
    pub const_u32: HashMap<String, u32>,
}

pub struct ConstDeclInfo<'a> {
    pub module: ModIdx,
    pub name: String,
    pub ty: Option<Ty>,
    pub value: Option<&'a ast::Expr>,
    pub span: Span,
}

pub struct Items<'a> {
    pub modules: Vec<ModuleScope>,
    pub mod_by_path: HashMap<String, ModIdx>,
    pub fns: Vec<FnDecl<'a>>,
    pub adts: Vec<AdtDecl>,
    pub foreigns: Vec<ForeignDeclInfo>,
    pub traits: Vec<TraitDecl<'a>>,
    pub trait_impls: Vec<TraitImplDecl>,
    pub inherent_impls: Vec<InherentImplDecl>,
    pub adt_kinds: Vec<AdtKind>,
    pub adt_names: Vec<String>,
    pub adt_scope_addrs: Vec<Option<ScopeAddr>>,
    pub adt_implicit_scope: Vec<bool>,
    pub consts: Vec<ConstDeclInfo<'a>>,
}

/// Tri-state outcome for trait impl matching so callers fail closed when
/// recursive blanket/conditional impl evaluation exceeds the depth limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraitMatchOutcome<T> {
    Matched(T),
    NotMatched,
    DepthExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundCheckOutcome {
    Satisfied,
    NotSatisfied,
    DepthExceeded,
}

type TraitSatKey = (Ty, TraitRef, Vec<Ty>, Vec<(String, Ty)>);

/// Stack-local memoization cache for a single top-level trait/normalization query
/// under fixed `env_generics`. Eliminates exponential re-checking across deeply
/// nested generic adapters (e.g., 18-layer `Map<Map<...>>`) while never caching
/// `DepthExceeded` results.
#[derive(Default)]
struct SolveMemo {
    norm: HashMap<Ty, Ty>,
    impl_match: HashMap<(usize, Ty), TraitMatchOutcome<Vec<Ty>>>,
    trait_sat: HashMap<TraitSatKey, BoundCheckOutcome>,
}

impl<'a> Items<'a> {
    pub fn adt(&self, adt: AdtRef) -> &AdtDecl {
        &self.adts[adt.0 as usize]
    }
    pub fn func(&self, f: FnRef) -> &FnDecl<'a> {
        &self.fns[f.0 as usize]
    }
    pub fn foreign(&self, f: ForeignRef) -> &ForeignDeclInfo {
        &self.foreigns[f.0 as usize]
    }
    pub fn trait_decl(&self, t: TraitRef) -> &TraitDecl<'a> {
        &self.traits[t.0 as usize]
    }
    pub fn const_decl(&self, c: ConstRef) -> &ConstDeclInfo<'a> {
        &self.consts[c.0 as usize]
    }
    pub(crate) fn resolve_adt_name_in(
        &self,
        from: ModIdx,
        prefix: &[String],
        types: &Types,
    ) -> Option<String> {
        match lookup_item_in(&self.modules, &self.mod_by_path, from, prefix) {
            Some(ItemRef::Adt(r)) => self.adt_names.get(r.0 as usize).cloned(),
            Some(ItemRef::TypeAlias(tm, ti)) => {
                let (_, target) = self.modules[tm.0 as usize].type_aliases[ti as usize];
                if let TyData::Adt { adt, .. } = types.data(target) {
                    self.adt_names.get(adt.0 as usize).cloned()
                } else {
                    None
                }
            }
            Some(ItemRef::Fn(_) | ItemRef::Foreign(_) | ItemRef::Trait(_) | ItemRef::Const(_))
            | None => None,
        }
    }

    /// Resolves a bare or module-qualified item path from module `from`.
    pub fn eval_const_u32(&self, expr: &ast::Expr, from: ModIdx) -> Option<u32> {
        eval_const_u32(expr, from, &self.modules, &self.mod_by_path)
    }

    pub fn lookup_item(&self, from: ModIdx, path: &[String]) -> Option<ItemRef> {
        lookup_item_in(&self.modules, &self.mod_by_path, from, path)
    }

    /// Cold-path helper: checks whether `path` resolves to an existing cross-module
    /// item that is inaccessible only because it is not marked `pub`.
    #[cold]
    #[inline(never)]
    pub fn lookup_private_item(&self, from: ModIdx, path: &[String]) -> Option<ItemRef> {
        lookup_private_item_in(&self.modules, &self.mod_by_path, from, path)
    }

    /// Cold-path helper: formats the valid in-scope name of `adt` as seen from
    /// module `from` (bare name when directly in scope or prelude, `{alias}.{Name}`
    /// when `from` imports `adt`'s defining module, or canonical `decl.name` fallback).
    #[cold]
    #[inline(never)]
    pub fn format_adt_in_module(&self, from: ModIdx, adt: AdtRef) -> String {
        let decl = self.adt(adt);
        let short_name = decl.name.rsplit('.').next().unwrap_or(decl.name.as_str());
        if let Some(scope) = self.modules.get(from.0 as usize) {
            if scope.names.get(short_name) == Some(&ItemRef::Adt(adt)) {
                return short_name.to_string();
            }
            let mut aliases: Vec<&str> = scope
                .imports
                .iter()
                .filter_map(|(alias, &target)| (target == decl.module).then_some(alias.as_str()))
                .collect();
            if !aliases.is_empty() {
                aliases.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
                return format!("{}.{short_name}", aliases[0]);
            }
        }
        decl.name.clone()
    }

    /// Returns the source declaration span of an item, when available.
    pub fn item_decl_span(&self, item: ItemRef) -> Option<Span> {
        match item {
            ItemRef::Fn(f) => Some(self.func(f).ast.span),
            ItemRef::Adt(a) => {
                let sp = self.adt(a).span;
                (sp != Span::default()).then_some(sp)
            }
            ItemRef::Foreign(f) => Some(self.foreign(f).span),
            ItemRef::Trait(t) => Some(self.trait_decl(t).span),
            ItemRef::TypeAlias(m, idx) => self.modules[m.0 as usize]
                .type_alias_spans
                .get(idx as usize)
                .copied(),
            ItemRef::Const(c) => Some(self.const_decl(c).span),
        }
    }

    pub fn item_kind_label(&self, item: ItemRef) -> &'static str {
        match item {
            ItemRef::Fn(_) => "function",
            ItemRef::Adt(a) => match self.adt(a).kind {
                AdtKind::Enum => "enum",
                AdtKind::Record => "struct",
            },
            ItemRef::Foreign(_) => "extern function",
            ItemRef::Trait(_) => "trait",
            ItemRef::TypeAlias(_, _) => "type alias",
            ItemRef::Const(_) => "constant",
        }
    }

    /// Resolves a path to an ADT, following type aliases whose target is an ADT.
    pub fn resolve_adt_of(&self, from: ModIdx, path: &[String], types: &Types) -> Option<AdtRef> {
        match self.lookup_item(from, path) {
            Some(ItemRef::Adt(adt)) => Some(adt),
            Some(ItemRef::TypeAlias(ta_mod, ta_idx)) => {
                let (_, target) = self.modules[ta_mod.0 as usize].type_aliases[ta_idx as usize];
                if let TyData::Adt { adt, .. } = types.data(target) {
                    Some(*adt)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Returns all trait bounds entailed by `bound` (starting with `bound` itself,
    /// followed by transitive supertraits with substituted type arguments and
    /// associated type bindings). Guards against cyclic supertrait hierarchies.
    pub fn supertrait_closure(
        &self,
        bound: &TraitBound,
        self_ty: Option<Ty>,
        types: &mut Types,
    ) -> Vec<TraitBound> {
        let mut result = Vec::new();
        let mut visited: Vec<TraitRef> = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(bound.clone());
        while let Some(cur) = queue.pop_front() {
            if visited.contains(&cur.trait_ref) {
                continue;
            }
            visited.push(cur.trait_ref);
            let tr = self.trait_decl(cur.trait_ref);
            let supertraits = tr.supertraits.clone();
            for st in supertraits {
                let inst_args: Vec<Ty> = st
                    .trait_args
                    .iter()
                    .map(|t| match self_ty {
                        Some(st_ty) => types.subst_with_self(*t, &cur.trait_args, st_ty),
                        None => types.subst(*t, &cur.trait_args),
                    })
                    .collect();
                let inst_assoc: Vec<(String, Ty)> = st
                    .assoc_bindings
                    .iter()
                    .map(|(n, t)| {
                        let sub = match self_ty {
                            Some(st_ty) => types.subst_with_self(*t, &cur.trait_args, st_ty),
                            None => types.subst(*t, &cur.trait_args),
                        };
                        (n.clone(), sub)
                    })
                    .collect();
                queue.push_back(TraitBound {
                    trait_ref: st.trait_ref,
                    trait_args: inst_args,
                    assoc_bindings: inst_assoc,
                });
            }
            result.push(cur);
        }
        result
    }

    /// Whether `ty` is `Copy` under the generic environment `env_generics`.
    pub fn is_copy_in_env(&self, ty: Ty, env_generics: &[GenericInfo], types: &mut Types) -> bool {
        self.is_copy_depth(ty, env_generics, types, 0)
    }

    fn is_copy_depth(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        let ty = self.normalize_ty_in_env(ty, env_generics, types);
        match types.data(types.shallow(ty)).clone() {
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Error => true,
            TyData::Tuple(items) | TyData::Union { members: items, .. } => items
                .iter()
                .all(|t| self.is_copy_depth(*t, env_generics, types, depth + 1)),
            TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
                self.is_copy_depth(element, env_generics, types, depth + 1)
            }
            TyData::Slice(_) | TyData::SelfParam => false,
            TyData::Ref { mutable, .. } => !mutable,
            TyData::ScopePtr { .. } => true,
            TyData::RawPtr { .. } => true,
            TyData::FnPtr { .. } => true,
            TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. } => false,
            TyData::OpaqueReturn { owner, .. } => self
                .fns
                .get(owner.0 as usize)
                .and_then(|f| f.opaque_return_bounds.as_ref())
                .is_some_and(|b| b.copy),
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::PoolKey(_),
            ) => true,
            TyData::Opaque(
                OpaqueKind::CVoid
                | OpaqueKind::Mutex(_)
                | OpaqueKind::MutexGuard(_)
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::Pool(_)
                | OpaqueKind::Vec(_)
                | OpaqueKind::VecIntoIter(_)
                | OpaqueKind::Cell(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskGroup
                | OpaqueKind::AsyncTaskReservation { .. },
            ) => false,
            TyData::ErrorUnion { ok, err } => {
                self.is_copy_depth(ok, env_generics, types, depth + 1)
                    && self.is_copy_depth(err, env_generics, types, depth + 1)
            }
            TyData::Param(i) => env_generics.get(i as usize).is_some_and(|g| g.copy),
            TyData::Adt { adt, args, .. } => {
                let decl = self.adt(adt);
                if decl.scope_addr.is_some() || decl.user_drop || decl.is_linear {
                    return false;
                }
                match decl.kind {
                    AdtKind::Record | AdtKind::Enum => {
                        let fields: Vec<Ty> = decl
                            .variants
                            .iter()
                            .flat_map(|v| v.fields.iter().map(|f| f.ty))
                            .collect();
                        fields.into_iter().all(|f| {
                            let t = types.subst(f, &args);
                            self.is_copy_depth(t, env_generics, types, depth + 1)
                        })
                    }
                }
            }
            TyData::Assoc { .. } | TyData::Var(_) => false,
        }
    }

    /// Returns `true` when `ty` carries a linear obligation (`zil_scope.md §5.1`).
    pub fn is_linear(&self, ty: Ty, env_generics: &[GenericInfo], types: &mut Types) -> bool {
        self.is_linear_depth(ty, env_generics, types, 0)
    }

    fn is_linear_depth(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
    ) -> bool {
        if depth > 24 {
            return false;
        }
        let ty = types.shallow(ty);
        match types.data(ty).clone() {
            TyData::Adt { adt, args, .. } => {
                let decl = self.adt(adt);
                if decl.is_linear {
                    return true;
                }
                let fields: Vec<Ty> = decl
                    .variants
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect();
                fields.into_iter().any(|f| {
                    let t = types.subst(f, &args);
                    self.is_linear_depth(t, env_generics, types, depth + 1)
                })
            }
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => elems
                .into_iter()
                .any(|e| self.is_linear_depth(e, env_generics, types, depth + 1)),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => {
                self.is_linear_depth(element, env_generics, types, depth + 1)
            }
            TyData::ErrorUnion { ok, err } => {
                self.is_linear_depth(ok, env_generics, types, depth + 1)
                    || self.is_linear_depth(err, env_generics, types, depth + 1)
            }
            TyData::Opaque(
                OpaqueKind::Pool(e)
                | OpaqueKind::Vec(e)
                | OpaqueKind::VecIntoIter(e)
                | OpaqueKind::Cell(e)
                | OpaqueKind::Mutex(e)
                | OpaqueKind::MutexGuard(e),
            ) => self.is_linear_depth(e, env_generics, types, depth + 1),
            TyData::Param(i) => env_generics.get(i as usize).is_some_and(|g| g.maybe_linear),
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Assoc { .. }
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error
            | TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskGroup
                | OpaqueKind::AsyncTaskReservation { .. },
            ) => false,
        }
    }

    /// Returns `true` when `ty` may safely be moved across thread boundaries (`zil_scope.md §9`).
    pub fn is_send(&self, ty: Ty, env_generics: &[GenericInfo], types: &mut Types) -> bool {
        self.is_send_depth(ty, env_generics, types, 0)
    }

    fn is_send_depth(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
    ) -> bool {
        if depth > 24 {
            return true;
        }
        let ty = types.shallow(ty);
        match types.data(ty).clone() {
            TyData::Ref {
                mutable: false,
                pointee,
                ..
            } => self.is_share_depth(pointee, env_generics, types, depth + 1),
            TyData::Ref {
                mutable: true,
                pointee,
                ..
            }
            | TyData::ScopePtr { pointee, .. } => {
                self.is_send_depth(pointee, env_generics, types, depth + 1)
            }
            TyData::RawPtr { .. } => false,
            TyData::Adt { adt, args, .. } => {
                let decl = self.adt(adt);
                if decl.not_send {
                    return false;
                }
                let fields: Vec<Ty> = decl
                    .variants
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect();
                fields.into_iter().all(|f| {
                    let t = types.subst(f, &args);
                    self.is_send_depth(t, env_generics, types, depth + 1)
                })
            }
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => elems
                .into_iter()
                .all(|e| self.is_send_depth(e, env_generics, types, depth + 1)),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => self.is_send_depth(element, env_generics, types, depth + 1),
            TyData::ErrorUnion { ok, err } => {
                self.is_send_depth(ok, env_generics, types, depth + 1)
                    && self.is_send_depth(err, env_generics, types, depth + 1)
            }
            TyData::Opaque(
                OpaqueKind::Pool(e)
                | OpaqueKind::Vec(e)
                | OpaqueKind::VecIntoIter(e)
                | OpaqueKind::Cell(e)
                | OpaqueKind::Mutex(e)
                | OpaqueKind::AsyncTask { result: e, .. },
            ) => self.is_send_depth(e, env_generics, types, depth + 1),
            TyData::Opaque(
                OpaqueKind::MutexGuard(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskReservation { .. }
                | OpaqueKind::ForeignHandle,
            ) => false,
            TyData::Param(i) => env_generics.get(i as usize).is_some_and(|g| g.send),
            TyData::OpaqueReturn { owner, .. } => self
                .fns
                .get(owner.0 as usize)
                .and_then(|f| f.opaque_return_bounds.as_ref())
                .is_some_and(|b| b.send),
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Assoc { .. }
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error
            | TyData::Opaque(
                OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => true,
        }
    }

    /// Returns `true` when `&T` may safely be shared across thread boundaries (`zil_scope.md §9`).
    pub fn is_share(&self, ty: Ty, env_generics: &[GenericInfo], types: &mut Types) -> bool {
        self.is_share_depth(ty, env_generics, types, 0)
    }

    fn is_share_depth(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
    ) -> bool {
        if depth > 24 {
            return true;
        }
        let ty = types.shallow(ty);
        match types.data(ty).clone() {
            TyData::Opaque(OpaqueKind::Cell(_)) | TyData::RawPtr { .. } => false,
            TyData::Opaque(OpaqueKind::Mutex(e)) => {
                self.is_send_depth(e, env_generics, types, depth + 1)
            }
            TyData::Opaque(
                OpaqueKind::Pool(e) | OpaqueKind::Vec(e) | OpaqueKind::VecIntoIter(e),
            ) => self.is_share_depth(e, env_generics, types, depth + 1),
            TyData::Opaque(
                OpaqueKind::MutexGuard(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskReservation { .. }
                | OpaqueKind::ForeignHandle,
            ) => false,
            TyData::Ref { pointee, .. } | TyData::ScopePtr { pointee, .. } => {
                self.is_share_depth(pointee, env_generics, types, depth + 1)
            }
            TyData::Adt { adt, args, .. } => {
                let decl = self.adt(adt);
                if decl.not_share || (decl.not_send && self.is_copy_in_env(ty, env_generics, types))
                {
                    return false;
                }
                let fields: Vec<Ty> = decl
                    .variants
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect();
                fields.into_iter().all(|f| {
                    let t = types.subst(f, &args);
                    self.is_share_depth(t, env_generics, types, depth + 1)
                })
            }
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => elems
                .into_iter()
                .all(|e| self.is_share_depth(e, env_generics, types, depth + 1)),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => {
                self.is_share_depth(element, env_generics, types, depth + 1)
            }
            TyData::ErrorUnion { ok, err } => {
                self.is_share_depth(ok, env_generics, types, depth + 1)
                    && self.is_share_depth(err, env_generics, types, depth + 1)
            }
            TyData::Param(i) => env_generics.get(i as usize).is_some_and(|g| g.share),
            TyData::OpaqueReturn { owner, .. } => self
                .fns
                .get(owner.0 as usize)
                .and_then(|f| f.opaque_return_bounds.as_ref())
                .is_some_and(|b| b.share),
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Assoc { .. }
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error
            | TyData::Opaque(
                OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => true,
        }
    }

    /// Matches a (possibly generic) trait impl's target pattern against `self_ty`
    /// and verifies all impl generic bounds and `where` predicates.
    /// Returns the substituted impl generic arguments if matched.
    pub fn match_impl(
        &self,
        imp: &TraitImplDecl,
        self_ty: Ty,
        types: &mut Types,
    ) -> Option<Vec<Ty>> {
        let mut memo = SolveMemo::default();
        match self.match_impl_depth(imp, self_ty, &[], types, 0, &mut memo) {
            TraitMatchOutcome::Matched(v) => Some(v),
            TraitMatchOutcome::NotMatched | TraitMatchOutcome::DepthExceeded => None,
        }
    }

    /// Matches an inherent `impl<...> Target` block against a concrete `self_ty`.
    /// Matches a trait impl against `self_ty` under the generic assumptions `env_generics`.
    pub fn match_impl_in_env(
        &self,
        imp: &TraitImplDecl,
        self_ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> Option<Vec<Ty>> {
        let mut memo = SolveMemo::default();
        match self.match_impl_depth(imp, self_ty, env_generics, types, 0, &mut memo) {
            TraitMatchOutcome::Matched(v) => Some(v),
            TraitMatchOutcome::NotMatched | TraitMatchOutcome::DepthExceeded => None,
        }
    }

    /// Returns true iff `trait_ref` is the canonical `std.iter.Close` trait.
    pub fn is_std_iter_close_trait(&self, trait_ref: TraitRef) -> bool {
        let Some(tr) = self.traits.get(trait_ref.0 as usize) else {
            return false;
        };
        tr.name == "std.iter.Close" && self.mod_by_path.get("std.iter").copied() == Some(tr.module)
    }

    /// Resolves the canonical `std.iter.Close::close(self)` implementation for `self_ty`,
    /// distinguishing `NotMatched` from `DepthExceeded` so callers fail closed on trait-solver
    /// recursion overflow rather than silently omitting `close(self)`.
    pub fn resolve_std_iter_close_checked(
        &self,
        self_ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> TraitMatchOutcome<(FnRef, Vec<Ty>)> {
        let mut memo = SolveMemo::default();
        let norm = self.normalize_ty_depth(self_ty, env_generics, types, 0, 0, &mut memo);
        let shallow = types.shallow(norm);
        if matches!(types.data(shallow), TyData::Ref { .. }) {
            return TraitMatchOutcome::NotMatched;
        }
        let mut saw_depth_exceeded = false;
        for imp in &self.trait_impls {
            if !self.is_std_iter_close_trait(imp.trait_ref) {
                continue;
            }
            let Some((_, fn_ref)) = imp.methods.iter().find(|(n, _)| n == "close") else {
                continue;
            };
            let impl_args =
                match self.match_impl_depth(imp, shallow, env_generics, types, 0, &mut memo) {
                    TraitMatchOutcome::Matched(args) => args,
                    TraitMatchOutcome::NotMatched => continue,
                    TraitMatchOutcome::DepthExceeded => {
                        saw_depth_exceeded = true;
                        continue;
                    }
                };
            let decl = self.func(*fn_ref);
            if decl.params.len() == 1
                && decl.generics.len() == impl_args.len()
                && !matches!(
                    types.data(types.shallow(decl.params[0].ty)),
                    TyData::Ref { .. }
                )
                && matches!(types.data(types.shallow(decl.result)), TyData::Unit)
            {
                return TraitMatchOutcome::Matched((*fn_ref, impl_args));
            }
        }
        if saw_depth_exceeded {
            TraitMatchOutcome::DepthExceeded
        } else {
            TraitMatchOutcome::NotMatched
        }
    }

    fn match_impl_depth(
        &self,
        imp: &TraitImplDecl,
        self_ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
        memo: &mut SolveMemo,
    ) -> TraitMatchOutcome<Vec<Ty>> {
        let key = (imp as *const TraitImplDecl as usize, self_ty);
        if let Some(cached) = memo.impl_match.get(&key) {
            return cached.clone();
        }
        if depth > 64 {
            return TraitMatchOutcome::DepthExceeded;
        }
        let mut bindings: Vec<Option<Ty>> = vec![None; imp.generics.len()];
        if !match_template(imp.target, self_ty, types, &mut bindings) {
            memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
            return TraitMatchOutcome::NotMatched;
        }
        let Some(impl_args) = bindings.into_iter().collect::<Option<Vec<Ty>>>() else {
            memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
            return TraitMatchOutcome::NotMatched;
        };
        // Verify all generic parameter bounds on the impl block.
        for (g, &arg) in imp.generics.iter().zip(impl_args.iter()) {
            let arg_shallow = types.shallow(arg);
            if matches!(types.data(arg_shallow), TyData::Error) {
                continue;
            }
            if g.copy && !self.is_copy_in_env(arg_shallow, env_generics, types) {
                memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                return TraitMatchOutcome::NotMatched;
            }
            if g.send && !self.is_send(arg_shallow, env_generics, types) {
                memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                return TraitMatchOutcome::NotMatched;
            }
            if g.share && !self.is_share(arg_shallow, env_generics, types) {
                memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                return TraitMatchOutcome::NotMatched;
            }
            if let Some((want_k, wp, wr)) = &g.callable
                && !self.satisfies_callable_bound_depth(
                    arg_shallow,
                    *want_k,
                    wp,
                    *wr,
                    &impl_args,
                    &[],
                    env_generics,
                    types,
                    depth,
                    memo,
                )
            {
                memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                return TraitMatchOutcome::NotMatched;
            }
            for bound in &g.traits {
                let inst_bound = TraitBound {
                    trait_ref: bound.trait_ref,
                    trait_args: bound
                        .trait_args
                        .iter()
                        .map(|t| types.subst(*t, &impl_args))
                        .collect(),
                    assoc_bindings: bound
                        .assoc_bindings
                        .iter()
                        .map(|(n, t)| (n.clone(), types.subst(*t, &impl_args)))
                        .collect(),
                };
                match self.satisfies_trait_bound_depth(
                    arg_shallow,
                    &inst_bound,
                    env_generics,
                    types,
                    depth + 1,
                    memo,
                ) {
                    BoundCheckOutcome::Satisfied => {}
                    BoundCheckOutcome::NotSatisfied => {
                        memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                        return TraitMatchOutcome::NotMatched;
                    }
                    BoundCheckOutcome::DepthExceeded => return TraitMatchOutcome::DepthExceeded,
                }
            }
        }
        // Verify additional `where` predicates on the impl block.
        for (subj, bound) in &imp.where_bounds {
            let inst_subj = types.subst(*subj, &impl_args);
            let inst_bound = TraitBound {
                trait_ref: bound.trait_ref,
                trait_args: bound
                    .trait_args
                    .iter()
                    .map(|t| types.subst(*t, &impl_args))
                    .collect(),
                assoc_bindings: bound
                    .assoc_bindings
                    .iter()
                    .map(|(n, t)| (n.clone(), types.subst(*t, &impl_args)))
                    .collect(),
            };
            match self.satisfies_trait_bound_depth(
                inst_subj,
                &inst_bound,
                env_generics,
                types,
                depth + 1,
                memo,
            ) {
                BoundCheckOutcome::Satisfied => {}
                BoundCheckOutcome::NotSatisfied => {
                    memo.impl_match.insert(key, TraitMatchOutcome::NotMatched);
                    return TraitMatchOutcome::NotMatched;
                }
                BoundCheckOutcome::DepthExceeded => return TraitMatchOutcome::DepthExceeded,
            }
        }
        let outcome = TraitMatchOutcome::Matched(impl_args);
        memo.impl_match.insert(key, outcome.clone());
        outcome
    }

    /// Returns instantiated bounds for a non-callable `-> #Trait` opaque return.
    pub fn opaque_return_bounds(
        &self,
        owner: FnRef,
        owner_args: &[Ty],
        types: &mut Types,
    ) -> Option<GenericInfo> {
        let mut info = self
            .fns
            .get(owner.0 as usize)?
            .opaque_return_bounds
            .clone()?;
        for b in &mut info.traits {
            b.trait_args = b
                .trait_args
                .iter()
                .map(|t| types.subst(*t, owner_args))
                .collect();
            b.assoc_bindings = b
                .assoc_bindings
                .iter()
                .map(|(n, t)| (n.clone(), types.subst(*t, owner_args)))
                .collect();
        }
        Some(info)
    }

    /// Checks whether `self_ty` satisfies `bound` (including supertrait entailment,
    /// associated type equality bindings, and blanket impl bounds) under `env_generics`.
    pub fn satisfies_trait_bound(
        &self,
        self_ty: Ty,
        bound: &TraitBound,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> bool {
        let mut memo = SolveMemo::default();
        matches!(
            self.satisfies_trait_bound_depth(self_ty, bound, env_generics, types, 0, &mut memo),
            BoundCheckOutcome::Satisfied
        )
    }

    fn satisfies_trait_bound_depth(
        &self,
        self_ty: Ty,
        bound: &TraitBound,
        env_generics: &[GenericInfo],
        types: &mut Types,
        depth: u32,
        memo: &mut SolveMemo,
    ) -> BoundCheckOutcome {
        if depth > 64 {
            return BoundCheckOutcome::DepthExceeded;
        }
        let self_ty = self.normalize_ty_depth(self_ty, env_generics, types, 0, depth, memo);
        let self_ty = types.shallow(self_ty);
        if matches!(types.data(self_ty), TyData::Error) {
            return BoundCheckOutcome::Satisfied;
        }
        let req_args: Vec<Ty> = bound
            .trait_args
            .iter()
            .map(|t| self.normalize_ty_depth(*t, env_generics, types, 0, depth, memo))
            .collect();
        let req_assoc: Vec<(String, Ty)> = bound
            .assoc_bindings
            .iter()
            .map(|(n, t)| {
                (
                    n.clone(),
                    self.normalize_ty_depth(*t, env_generics, types, 0, depth, memo),
                )
            })
            .collect();
        let sat_key: TraitSatKey = (
            self_ty,
            bound.trait_ref,
            req_args.clone(),
            req_assoc.clone(),
        );
        if let Some(&cached) = memo.trait_sat.get(&sat_key) {
            return cached;
        }

        // 1. Check generic parameter bounds or opaque return bounds and their transitive supertrait closure.
        let param_or_opaque_bounds: Option<Vec<TraitBound>> = match types.data(self_ty).clone() {
            TyData::Param(idx) => env_generics.get(idx as usize).map(|g| g.traits.clone()),
            TyData::OpaqueReturn { owner, owner_args } => self
                .opaque_return_bounds(owner, &owner_args, types)
                .map(|g| g.traits),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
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
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        };
        if let Some(declared_bounds) = param_or_opaque_bounds {
            for g_bound in &declared_bounds {
                for entailed in self.supertrait_closure(g_bound, Some(self_ty), types) {
                    if entailed.trait_ref != bound.trait_ref {
                        continue;
                    }
                    let ent_args: Vec<Ty> = entailed
                        .trait_args
                        .iter()
                        .map(|t| self.normalize_ty_depth(*t, env_generics, types, 0, depth, memo))
                        .collect();
                    if ent_args != req_args {
                        continue;
                    }
                    let assoc_ok = req_assoc.iter().all(|(aname, req_ty)| {
                        if let Some((_, rhs)) =
                            entailed.assoc_bindings.iter().find(|(n, _)| n == aname)
                        {
                            let norm_rhs =
                                self.normalize_ty_depth(*rhs, env_generics, types, 0, depth, memo);
                            norm_rhs == *req_ty
                        } else {
                            let proj = types.intern(TyData::Assoc {
                                base: self_ty,
                                trait_ref: Some(bound.trait_ref),
                                name: aname.clone(),
                            });
                            let norm_proj =
                                self.normalize_ty_depth(proj, env_generics, types, 0, depth, memo);
                            norm_proj == *req_ty
                        }
                    });
                    if assoc_ok {
                        memo.trait_sat.insert(sat_key, BoundCheckOutcome::Satisfied);
                        return BoundCheckOutcome::Satisfied;
                    }
                }
            }
        }

        // 2. Check declared trait impls (concrete and blanket impls).
        let mut saw_depth_exceeded = false;
        for imp in &self.trait_impls {
            if imp.trait_ref != bound.trait_ref {
                continue;
            }
            let impl_args =
                match self.match_impl_depth(imp, self_ty, env_generics, types, depth + 1, memo) {
                    TraitMatchOutcome::Matched(args) => args,
                    TraitMatchOutcome::NotMatched => continue,
                    TraitMatchOutcome::DepthExceeded => {
                        saw_depth_exceeded = true;
                        continue;
                    }
                };
            let imp_targs: Vec<Ty> = imp
                .trait_args
                .iter()
                .map(|t| {
                    let s = types.subst(*t, &impl_args);
                    self.normalize_ty_depth(s, env_generics, types, 0, depth, memo)
                })
                .collect();
            if imp_targs != req_args {
                continue;
            }
            let assoc_ok = req_assoc.iter().all(|(aname, req_ty)| {
                if let Some((_, rhs)) = imp.assoc_types.iter().find(|(n, _)| n == aname) {
                    let s = types.subst(*rhs, &impl_args);
                    let norm = self.normalize_ty_depth(s, env_generics, types, 0, depth, memo);
                    norm == *req_ty
                } else {
                    let proj = types.intern(TyData::Assoc {
                        base: self_ty,
                        trait_ref: None,
                        name: aname.clone(),
                    });
                    let norm = self.normalize_ty_depth(proj, env_generics, types, 0, depth, memo);
                    norm == *req_ty
                }
            });
            if assoc_ok {
                memo.trait_sat.insert(sat_key, BoundCheckOutcome::Satisfied);
                return BoundCheckOutcome::Satisfied;
            }
        }

        if saw_depth_exceeded {
            BoundCheckOutcome::DepthExceeded
        } else {
            memo.trait_sat
                .insert(sat_key, BoundCheckOutcome::NotSatisfied);
            BoundCheckOutcome::NotSatisfied
        }
    }

    /// Read-only check for whether `ty` mentions `Self` (including unbound `Self.Assoc`)
    /// after substituting `trait_args` and `assoc_bindings`.
    fn ty_contains_unbound_self(
        &self,
        ty: Ty,
        tr: TraitRef,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        types: &Types,
        depth: u32,
    ) -> bool {
        if depth > 32 {
            return true;
        }
        let ty = types.shallow(ty);
        match types.data(ty) {
            TyData::SelfParam => true,
            TyData::Param(idx) => trait_args.get(*idx as usize).is_some_and(|t| {
                self.ty_contains_unbound_self(*t, tr, &[], assoc_bindings, types, depth + 1)
            }),
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                if matches!(types.data(types.shallow(*base)), TyData::SelfParam)
                    && (trait_ref.is_none() || *trait_ref == Some(tr))
                {
                    if let Some((_, bound)) = assoc_bindings.iter().find(|(n, _)| n == name) {
                        self.ty_contains_unbound_self(
                            *bound,
                            tr,
                            &[],
                            assoc_bindings,
                            types,
                            depth + 1,
                        )
                    } else {
                        true
                    }
                } else {
                    self.ty_contains_unbound_self(
                        *base,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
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
            | TyData::Slice(pointee) => self.ty_contains_unbound_self(
                *pointee,
                tr,
                trait_args,
                assoc_bindings,
                types,
                depth + 1,
            ),
            TyData::Tuple(ts) | TyData::Union { members: ts, .. } => ts.iter().any(|t| {
                self.ty_contains_unbound_self(*t, tr, trait_args, assoc_bindings, types, depth + 1)
            }),
            TyData::ErrorUnion { ok, err } => {
                self.ty_contains_unbound_self(*ok, tr, trait_args, assoc_bindings, types, depth + 1)
                    || self.ty_contains_unbound_self(
                        *err,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
            }
            TyData::Adt { args, .. } => args.iter().any(|t| {
                self.ty_contains_unbound_self(*t, tr, trait_args, assoc_bindings, types, depth + 1)
            }),
            TyData::FnPtr { params, result, .. } | TyData::ImplCallable { params, result, .. } => {
                params.iter().any(|p| {
                    self.ty_contains_unbound_self(
                        *p,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                }) || self.ty_contains_unbound_self(
                    *result,
                    tr,
                    trait_args,
                    assoc_bindings,
                    types,
                    depth + 1,
                )
            }
            TyData::DynCallable { params, result, .. } => {
                params.iter().any(|t| {
                    self.ty_contains_unbound_self(
                        *t,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                }) || self.ty_contains_unbound_self(
                    *result,
                    tr,
                    trait_args,
                    assoc_bindings,
                    types,
                    depth + 1,
                )
            }
            TyData::Dyn {
                trait_args: ta,
                assoc_bindings: ab,
                ..
            }
            | TyData::BoxDyn {
                trait_args: ta,
                assoc_bindings: ab,
                ..
            } => {
                ta.iter().any(|t| {
                    self.ty_contains_unbound_self(
                        *t,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                }) || ab.iter().any(|(_, t)| {
                    self.ty_contains_unbound_self(
                        *t,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                })
            }
            TyData::Opaque(kind) => match kind {
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup => false,
                OpaqueKind::Mutex(t)
                | OpaqueKind::MutexGuard(t)
                | OpaqueKind::Pool(t)
                | OpaqueKind::Vec(t)
                | OpaqueKind::VecIntoIter(t)
                | OpaqueKind::Cell(t)
                | OpaqueKind::AsyncTask { result: t, .. } => self.ty_contains_unbound_self(
                    *t,
                    tr,
                    trait_args,
                    assoc_bindings,
                    types,
                    depth + 1,
                ),
                OpaqueKind::AsyncTaskReservation {
                    type_args,
                    params,
                    result,
                    ..
                } => {
                    type_args.iter().any(|t| {
                        self.ty_contains_unbound_self(
                            *t,
                            tr,
                            trait_args,
                            assoc_bindings,
                            types,
                            depth + 1,
                        )
                    }) || params.iter().any(|t| {
                        self.ty_contains_unbound_self(
                            *t,
                            tr,
                            trait_args,
                            assoc_bindings,
                            types,
                            depth + 1,
                        )
                    }) || self.ty_contains_unbound_self(
                        *result,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                }
                OpaqueKind::ForeignCallback { params, result } => {
                    params.iter().any(|t| {
                        self.ty_contains_unbound_self(
                            *t,
                            tr,
                            trait_args,
                            assoc_bindings,
                            types,
                            depth + 1,
                        )
                    }) || self.ty_contains_unbound_self(
                        *result,
                        tr,
                        trait_args,
                        assoc_bindings,
                        types,
                        depth + 1,
                    )
                }
            },
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Closure { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::ConstParam(_)
            | TyData::Var(_)
            | TyData::Error => false,
        }
    }

    /// Tier-2 method-level `dyn` dispatchability check (`spec/traits.md §5`):
    /// determines whether trait method `m` can enter the vtable for `dyn Trait<...>`.
    pub fn check_dyn_method_dispatchable(
        &self,
        tr: TraitRef,
        m: &TraitMethodDecl<'_>,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        types: &Types,
    ) -> Result<(), String> {
        let decl_name = &self.trait_decl(tr).name;
        if !m.generics.is_empty() {
            return Err(format!(
                "method `{}` on `dyn {decl_name}` is not dyn-dispatchable: it has generic type parameters (`spec/traits.md §5`)",
                m.name
            ));
        }
        let Some(&first) = m.params.first() else {
            return Err(format!(
                "method `{}` on `dyn {decl_name}` is not dyn-dispatchable: it has no `self` receiver (`spec/traits.md §5`)",
                m.name
            ));
        };
        let valid_receiver = match *types.data(types.shallow(first)) {
            TyData::SelfParam => true,
            TyData::Ref { pointee, .. } => {
                matches!(*types.data(types.shallow(pointee)), TyData::SelfParam)
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Tuple(_)
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::Adt { .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::Union { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::Assoc { .. }
            | TyData::Var(_)
            | TyData::Error => false,
        };
        if !valid_receiver {
            return Err(format!(
                "method `{}` on `dyn {decl_name}` is not dyn-dispatchable: it has no `self` receiver (`spec/traits.md §5`)",
                m.name
            ));
        }
        for &p in m.params.iter().skip(1) {
            if self.ty_contains_unbound_self(p, tr, trait_args, assoc_bindings, types, 0) {
                return Err(format!(
                    "method `{}` on `dyn {decl_name}` is not dyn-dispatchable: it references `Self` in a parameter type (`spec/traits.md §5`)",
                    m.name
                ));
            }
        }
        if self.ty_contains_unbound_self(m.result, tr, trait_args, assoc_bindings, types, 0) {
            return Err(format!(
                "method `{}` on `dyn {decl_name}` is not dyn-dispatchable: it references `Self` in its return type (`spec/traits.md §5`)",
                m.name
            ));
        }
        Ok(())
    }

    /// Returns the ordered indices into `self.trait_decl(tr).methods` of all methods
    /// eligible to enter the vtable for `dyn Trait<trait_args, assoc_bindings>` (`spec/traits.md §5`).
    pub fn dyn_dispatchable_methods(
        &self,
        tr: TraitRef,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        types: &Types,
    ) -> Vec<usize> {
        self.trait_decl(tr)
            .methods
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| {
                self.check_dyn_method_dispatchable(tr, m, trait_args, assoc_bindings, types)
                    .ok()
                    .map(|()| idx)
            })
            .collect()
    }

    fn trait_has_supertrait_cycle(&self, tr: TraitRef) -> bool {
        fn dfs(cur: usize, traits: &[TraitDecl<'_>], state: &mut [u8]) -> bool {
            state[cur] = 1;
            for st in &traits[cur].supertraits {
                let next = st.trait_ref.0 as usize;
                if next >= traits.len() {
                    continue;
                }
                if state[next] == 1 || (state[next] == 0 && dfs(next, traits, state)) {
                    return true;
                }
            }
            state[cur] = 2;
            false
        }
        let mut state = vec![0u8; self.traits.len()];
        let idx = tr.0 as usize;
        idx < self.traits.len() && dfs(idx, &self.traits, &mut state)
    }

    /// Tier-1 Trait-level `dyn` validity check (`spec/traits.md §5`):
    /// - Type argument arity matches the trait declaration.
    /// - Every declared associated type is bound and every binding names a declared associated type.
    /// - The trait has no cyclic supertrait hierarchy.
    /// - At least one method satisfies Tier-2 dyn dispatchability (non-dispatchable methods
    ///   are excluded from the vtable rather than disqualifying the entire trait).
    pub fn check_dyn_object_safe(
        &self,
        tr: TraitRef,
        trait_args: &[Ty],
        assoc_bindings: &[(String, Ty)],
        types: &Types,
    ) -> Result<(), String> {
        let decl = self.trait_decl(tr);
        if trait_args.len() != decl.generics.len() {
            return Err(format!(
                "trait `{}` expects {} type argument(s), found {}",
                decl.name,
                decl.generics.len(),
                trait_args.len()
            ));
        }
        for (name, _) in assoc_bindings {
            if !decl.assoc_types.iter().any(|a| a == name) {
                return Err(format!(
                    "trait `{}` has no associated type `{name}`",
                    decl.name
                ));
            }
        }
        for assoc in &decl.assoc_types {
            if !assoc_bindings.iter().any(|(n, _)| n == assoc) {
                return Err(format!(
                    "trait `{}` cannot form a `dyn` type: associated type `{assoc}` must be bound (`spec/traits.md §5`)",
                    decl.name
                ));
            }
        }
        if self.trait_has_supertrait_cycle(tr) {
            return Err(format!(
                "trait `{}` cannot form a `dyn` type: cyclic supertrait hierarchy (`spec/traits.md §5`)",
                decl.name
            ));
        }
        if self
            .dyn_dispatchable_methods(tr, trait_args, assoc_bindings, types)
            .is_empty()
        {
            return Err(format!(
                "trait `{}` is not object-safe: it has no dyn-dispatchable methods (`spec/traits.md §5`)",
                decl.name
            ));
        }
        Ok(())
    }

    /// Matches a (possibly generic) inherent impl's target pattern against `self_ty`.
    /// Returns the substituted impl generic arguments if matched.
    pub fn match_inherent_impl(
        &self,
        imp: &InherentImplDecl,
        self_ty: Ty,
        types: &Types,
    ) -> Option<Vec<Ty>> {
        let mut bindings: Vec<Option<Ty>> = vec![None; imp.generics.len()];
        if !match_template(imp.target, self_ty, types, &mut bindings) {
            return None;
        }
        bindings.into_iter().collect()
    }

    /// Normalizes associated type projections (`Drain<Item>.Item -> Item`, etc.)
    /// wherever the base type matches a declared trait impl.
    pub fn normalize_ty(&self, ty: Ty, types: &mut Types) -> Ty {
        let mut memo = SolveMemo::default();
        self.normalize_ty_depth(ty, &[], types, 0, 0, &mut memo)
    }

    /// Normalizes associated type projections under generic environment `env_generics`
    /// (so `T.Item` normalizes to `U` when `T: Container<Item = U>` is in scope).
    pub fn normalize_ty_in_env(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> Ty {
        let mut memo = SolveMemo::default();
        self.normalize_ty_depth(ty, env_generics, types, 0, 0, &mut memo)
    }

    /// Resolves the callable signature `(kind, params, result)` of `ty` under `env_generics`,
    /// implementing closure borrow forwarding (`F^: Fn^`, `F~: Fn^ | Fn~`, never forwarding `Fn` once)
    /// and plain `FnPtr` satisfying `Fn^` (`spec/traits.md §2.1, §2.4`).
    pub fn callable_sig_in_env(
        &self,
        base: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> Option<(ClosureKind, Vec<Ty>, Ty)> {
        let base = types.shallow(base);
        match types.data(base).clone() {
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
            } => Some((kind, params, result)),
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                ..
            } => (!requires_trust).then_some((ClosureKind::Fn, params, result)),
            TyData::Ref {
                mutable, pointee, ..
            } => {
                let (inner_kind, params, result) =
                    self.callable_sig_in_env(pointee, env_generics, types)?;
                let forwarded_kind = match (mutable, inner_kind) {
                    (false, ClosureKind::Fn) => Some(ClosureKind::Fn),
                    (true, ClosureKind::Fn) => Some(ClosureKind::Fn),
                    (true, ClosureKind::FnMut) => Some(ClosureKind::FnMut),
                    (false, ClosureKind::FnMut | ClosureKind::FnOnce)
                    | (true, ClosureKind::FnOnce) => None,
                }?;
                Some((forwarded_kind, params, result))
            }
            TyData::Param(idx) => env_generics
                .get(idx as usize)
                .and_then(|g| g.callable.clone()),
            TyData::OpaqueReturn { owner, owner_args } => self
                .opaque_return_bounds(owner, &owner_args, types)
                .and_then(|g| g.callable),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        }
    }

    /// Single source of truth for checking whether `ty` satisfies a callable bound
    /// `(want_k, want_params, want_result)` after substituting `subst_args` under `env_generics`.
    #[allow(clippy::too_many_arguments)]
    pub fn satisfies_callable_bound(
        &self,
        ty: Ty,
        want_k: ClosureKind,
        want_params: &[Ty],
        want_result: Ty,
        subst_args: &[Ty],
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> bool {
        self.satisfies_callable_bound_with_scopes(
            ty,
            want_k,
            want_params,
            want_result,
            subst_args,
            &[],
            env_generics,
            types,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn satisfies_callable_bound_with_scopes(
        &self,
        ty: Ty,
        want_k: ClosureKind,
        want_params: &[Ty],
        want_result: Ty,
        subst_args: &[Ty],
        scope_addrs: &[crate::ty::ScopeAddrSpec],
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> bool {
        let mut memo = SolveMemo::default();
        self.satisfies_callable_bound_depth(
            ty,
            want_k,
            want_params,
            want_result,
            subst_args,
            scope_addrs,
            env_generics,
            types,
            0,
            &mut memo,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn satisfies_callable_bound_depth(
        &self,
        ty: Ty,
        want_k: ClosureKind,
        want_params: &[Ty],
        want_result: Ty,
        subst_args: &[Ty],
        scope_addrs: &[crate::ty::ScopeAddrSpec],
        env_generics: &[GenericInfo],
        types: &mut Types,
        solve_depth: u32,
        memo: &mut SolveMemo,
    ) -> bool {
        let resolved = self.normalize_ty_depth(ty, env_generics, types, 0, solve_depth, memo);
        let resolved = types.shallow(resolved);
        if matches!(types.data(resolved), TyData::Error | TyData::Var(_)) {
            return true;
        }
        let Some((got_k, got_params, got_res)) =
            self.callable_sig_in_env(resolved, env_generics, types)
        else {
            return false;
        };
        let kind_ok = matches!(
            (got_k, want_k),
            (ClosureKind::Fn, _)
                | (ClosureKind::FnMut, ClosureKind::FnMut | ClosureKind::FnOnce)
                | (ClosureKind::FnOnce, ClosureKind::FnOnce)
        );
        if !kind_ok || got_params.len() != want_params.len() {
            return false;
        }
        for (&gp, &wp) in got_params.iter().zip(want_params.iter()) {
            let gp_n = self.normalize_ty_depth(gp, env_generics, types, 0, solve_depth, memo);
            let gp_n = types.erase_regions(gp_n);
            let wp_s = types.subst(wp, subst_args);
            let wp_s = if scope_addrs.is_empty() {
                wp_s
            } else {
                types.subst_scope_addrs(wp_s, scope_addrs)
            };
            let wp_n = self.normalize_ty_depth(wp_s, env_generics, types, 0, solve_depth, memo);
            let wp_n = types.erase_regions(wp_n);
            if matches!(types.data(gp_n), TyData::Error | TyData::Var(_))
                || matches!(types.data(wp_n), TyData::Error | TyData::Var(_))
            {
                continue;
            }
            if gp_n != wp_n {
                return false;
            }
        }
        let gr_n = self.normalize_ty_depth(got_res, env_generics, types, 0, solve_depth, memo);
        let gr_n = types.erase_regions(gr_n);
        let wr_s = types.subst(want_result, subst_args);
        let wr_s = if scope_addrs.is_empty() {
            wr_s
        } else {
            types.subst_scope_addrs(wr_s, scope_addrs)
        };
        let wr_n = self.normalize_ty_depth(wr_s, env_generics, types, 0, solve_depth, memo);
        let wr_n = types.erase_regions(wr_n);
        if matches!(types.data(gr_n), TyData::Error | TyData::Var(_))
            || matches!(types.data(wr_n), TyData::Error | TyData::Var(_))
        {
            return true;
        }
        gr_n == wr_n
    }

    fn callable_output_ty(
        &self,
        base: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
    ) -> Option<Ty> {
        self.callable_sig_in_env(base, env_generics, types)
            .map(|(_, _, r)| r)
    }

    fn normalize_ty_depth(
        &self,
        ty: Ty,
        env_generics: &[GenericInfo],
        types: &mut Types,
        norm_depth: u32,
        solve_depth: u32,
        memo: &mut SolveMemo,
    ) -> Ty {
        let ty = types.shallow(ty);
        if matches!(
            types.data(ty),
            TyData::Unit
                | TyData::Type
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Bool
                | TyData::Never
                | TyData::Int(_)
                | TyData::Float(_)
                | TyData::Dyn { .. }
                | TyData::DynCallable { .. }
                | TyData::BoxDyn { .. }
                | TyData::Param(_)
                | TyData::SelfParam
                | TyData::Var(_)
                | TyData::Error
                | TyData::Opaque(
                    OpaqueKind::ForeignHandle
                        | OpaqueKind::CVoid
                        | OpaqueKind::SyncCell(_)
                        | OpaqueKind::ScopeArena(_)
                        | OpaqueKind::PoolKey(_)
                        | OpaqueKind::AsyncTaskScope(_)
                        | OpaqueKind::AsyncTaskGroup,
                )
        ) {
            return ty;
        }
        if let Some(&cached) = memo.norm.get(&ty) {
            return cached;
        }
        if norm_depth > 64 || solve_depth > 64 {
            return ty;
        }
        let mut cacheable = true;
        let out = match types.data(ty).clone() {
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.normalize_ty_depth(
                    base,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                let mut resolved = None;
                if trait_ref.is_none()
                    && name == "Output"
                    && let Some(out_ty) = self.callable_output_ty(base, env_generics, types)
                    && out_ty != ty
                {
                    resolved = Some(self.normalize_ty_depth(
                        out_ty,
                        env_generics,
                        types,
                        norm_depth + 1,
                        solve_depth,
                        memo,
                    ));
                }
                // 1. Check generic parameter or opaque return associated type equality bindings in scope.
                if resolved.is_none() {
                    let assoc_source_bounds: Option<Vec<TraitBound>> =
                        match types.data(types.shallow(base)).clone() {
                            TyData::Param(idx) => {
                                env_generics.get(idx as usize).map(|g| g.traits.clone())
                            }
                            TyData::OpaqueReturn { owner, owner_args } => self
                                .opaque_return_bounds(owner, &owner_args, types)
                                .map(|g| g.traits),
                            TyData::Unit
                            | TyData::Bool
                            | TyData::Never
                            | TyData::Int(_)
                            | TyData::Float(_)
                            | TyData::Adt { .. }
                            | TyData::Tuple(_)
                            | TyData::Union { .. }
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
                            | TyData::DynCallable { .. }
                            | TyData::BoxDyn { .. }
                            | TyData::SelfParam
                            | TyData::Assoc { .. }
                            | TyData::ArrayConst { .. }
                            | TyData::ConstParam(_)
                            | TyData::ConstU32(_)
                            | TyData::Type
                            | TyData::Var(_)
                            | TyData::Error => None,
                        };
                    if let Some(declared_bounds) = assoc_source_bounds {
                        'outer: for g_bound in &declared_bounds {
                            for entailed in self.supertrait_closure(g_bound, Some(base), types) {
                                if trait_ref.is_some_and(|tr| tr != entailed.trait_ref) {
                                    continue;
                                }
                                if let Some((_, rhs)) =
                                    entailed.assoc_bindings.iter().find(|(n, _)| *n == name)
                                {
                                    resolved = Some(self.normalize_ty_depth(
                                        *rhs,
                                        env_generics,
                                        types,
                                        norm_depth + 1,
                                        solve_depth,
                                        memo,
                                    ));
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
                // 2. Check declared trait impls (respecting trait_ref when qualified).
                if resolved.is_none() {
                    for imp in &self.trait_impls {
                        if trait_ref.is_some_and(|tr| tr != imp.trait_ref) {
                            continue;
                        }
                        if let Some((_, rhs)) = imp.assoc_types.iter().find(|(n, _)| *n == name) {
                            match self.match_impl_depth(
                                imp,
                                base,
                                env_generics,
                                types,
                                solve_depth + 1,
                                memo,
                            ) {
                                TraitMatchOutcome::Matched(impl_args) => {
                                    let subst = types.subst(*rhs, &impl_args);
                                    resolved = Some(self.normalize_ty_depth(
                                        subst,
                                        env_generics,
                                        types,
                                        norm_depth + 1,
                                        solve_depth + 1,
                                        memo,
                                    ));
                                    break;
                                }
                                TraitMatchOutcome::NotMatched => {}
                                TraitMatchOutcome::DepthExceeded => {
                                    cacheable = false;
                                }
                            }
                        }
                    }
                }
                resolved.unwrap_or_else(|| {
                    types.intern(TyData::Assoc {
                        base,
                        trait_ref,
                        name,
                    })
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
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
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
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                types.intern(TyData::Tuple(items))
            }
            TyData::Array { element, length } => {
                let element = self.normalize_ty_depth(
                    element,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Array { element, length })
            }
            TyData::Slice(element) => {
                let element = self.normalize_ty_depth(
                    element,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.normalize_ty_depth(
                    pointee,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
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
                let pointee = self.normalize_ty_depth(
                    pointee,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.normalize_ty_depth(
                    pointee,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(OpaqueKind::Mutex(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)))
            }
            TyData::Opaque(OpaqueKind::MutexGuard(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)))
            }
            TyData::Opaque(OpaqueKind::Pool(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::Pool(elem)))
            }
            TyData::Opaque(OpaqueKind::Vec(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::Vec(elem)))
            }
            TyData::Opaque(OpaqueKind::VecIntoIter(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem)))
            }
            TyData::Opaque(OpaqueKind::Cell(elem)) => {
                let elem = self.normalize_ty_depth(
                    elem,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::Cell(elem)))
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                let params = params
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                    params,
                    result,
                }))
            }
            TyData::Opaque(OpaqueKind::AsyncTask { region, result }) => {
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }))
            }
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            }) => {
                let type_args = type_args
                    .into_iter()
                    .map(|t| {
                        self.normalize_ty_depth(
                            t,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.normalize_ty_depth(
                            t,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                }))
            }
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => ty,
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                types.canonicalize_union_raw(items, dedup)
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.normalize_ty_depth(
                    ok,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                let err = self.normalize_ty_depth(
                    err,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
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
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                let result = self.normalize_ty_depth(
                    result,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                types.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .into_iter()
                    .map(|a| {
                        self.normalize_ty_depth(
                            a,
                            env_generics,
                            types,
                            norm_depth + 1,
                            solve_depth,
                            memo,
                        )
                    })
                    .collect();
                types.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.normalize_ty_depth(
                    element,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                let length = self.normalize_ty_depth(
                    length,
                    env_generics,
                    types,
                    norm_depth + 1,
                    solve_depth,
                    memo,
                );
                if let TyData::ConstU32(n) = *types.data(length) {
                    types.intern(TyData::Array { element, length: n })
                } else {
                    types.intern(TyData::ArrayConst { element, length })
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
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
        };
        if cacheable {
            memo.norm.insert(ty, out);
        }
        out
    }
}

fn match_template(template: Ty, concrete: Ty, types: &Types, bindings: &mut [Option<Ty>]) -> bool {
    let concrete = types.shallow(concrete);
    if let TyData::Param(i) = *types.data(template) {
        let Some(slot) = bindings.get_mut(i as usize) else {
            return false;
        };
        return match *slot {
            None => {
                *slot = Some(concrete);
                true
            }
            Some(prev) => prev == concrete,
        };
    }
    match (types.data(template), types.data(concrete)) {
        (
            TyData::Adt {
                adt: a1, args: xs, ..
            },
            TyData::Adt {
                adt: a2, args: ys, ..
            },
        ) => {
            a1 == a2
                && xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(x, y)| match_template(*x, *y, types, bindings))
        }
        (
            TyData::Ref {
                mutable: m1,
                pointee: p1,
                ..
            },
            TyData::Ref {
                mutable: m2,
                pointee: p2,
                ..
            },
        ) => m1 == m2 && match_template(*p1, *p2, types, bindings),
        (TyData::ScopePtr { pointee: p1, .. }, TyData::ScopePtr { pointee: p2, .. }) => {
            match_template(*p1, *p2, types, bindings)
        }
        (TyData::Opaque(OpaqueKind::Pool(e1)), TyData::Opaque(OpaqueKind::Pool(e2))) => {
            match_template(*e1, *e2, types, bindings)
        }
        (TyData::Opaque(OpaqueKind::Vec(e1)), TyData::Opaque(OpaqueKind::Vec(e2))) => {
            match_template(*e1, *e2, types, bindings)
        }
        (
            TyData::Opaque(OpaqueKind::VecIntoIter(e1)),
            TyData::Opaque(OpaqueKind::VecIntoIter(e2)),
        ) => match_template(*e1, *e2, types, bindings),
        (TyData::Opaque(OpaqueKind::Cell(e1)), TyData::Opaque(OpaqueKind::Cell(e2))) => {
            match_template(*e1, *e2, types, bindings)
        }
        (
            TyData::Opaque(OpaqueKind::AsyncTask { result: e1, .. }),
            TyData::Opaque(OpaqueKind::AsyncTask { result: e2, .. }),
        ) => match_template(*e1, *e2, types, bindings),
        (TyData::Tuple(xs), TyData::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(x, y)| match_template(*x, *y, types, bindings))
        }
        (
            TyData::Array {
                element: e1,
                length: l1,
            },
            TyData::Array {
                element: e2,
                length: l2,
            },
        ) => l1 == l2 && match_template(*e1, *e2, types, bindings),
        (TyData::Slice(e1), TyData::Slice(e2)) => match_template(*e1, *e2, types, bindings),
        _ => template == concrete,
    }
}

fn lookup_item_in(
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    from: ModIdx,
    path: &[String],
) -> Option<ItemRef> {
    let from_scope = &modules[from.0 as usize];
    match path {
        [name] => from_scope.names.get(name).copied(),
        [alias, name] => {
            let target = from_scope
                .imports
                .get(alias)
                .copied()
                .or_else(|| from_scope.import_paths.get(alias).copied())
                .or_else(|| {
                    (!from_scope.strict_imports)
                        .then(|| mod_by_path.get(alias).copied())
                        .flatten()
                })?;
            let scope = &modules[target.0 as usize];
            if target != from && !scope.publics.contains(name) {
                return None;
            }
            scope.names.get(name).copied()
        }
        parts if parts.len() >= 3 => {
            let mod_path = parts[..parts.len() - 1].join(".");
            let name = parts.last()?;
            let target = from_scope
                .import_paths
                .get(&mod_path)
                .copied()
                .or_else(|| {
                    (!from_scope.strict_imports)
                        .then(|| mod_by_path.get(&mod_path).copied())
                        .flatten()
                })?;
            let scope = &modules[target.0 as usize];
            if target != from && !scope.publics.contains(name) {
                return None;
            }
            scope.names.get(name).copied()
        }
        _ => None,
    }
}

fn lookup_private_item_in(
    modules: &[ModuleScope],
    mod_by_path: &HashMap<String, ModIdx>,
    from: ModIdx,
    path: &[String],
) -> Option<ItemRef> {
    let from_scope = &modules[from.0 as usize];
    match path {
        [alias, name] => {
            let target = from_scope
                .imports
                .get(alias)
                .copied()
                .or_else(|| from_scope.import_paths.get(alias).copied())
                .or_else(|| {
                    (!from_scope.strict_imports)
                        .then(|| mod_by_path.get(alias).copied())
                        .flatten()
                })?;
            let scope = &modules[target.0 as usize];
            if target != from && !scope.publics.contains(name) {
                return scope.names.get(name).copied();
            }
            None
        }
        parts if parts.len() >= 3 => {
            let mod_path = parts[..parts.len() - 1].join(".");
            let name = parts.last()?;
            let target = from_scope
                .import_paths
                .get(&mod_path)
                .copied()
                .or_else(|| {
                    (!from_scope.strict_imports)
                        .then(|| mod_by_path.get(&mod_path).copied())
                        .flatten()
                })?;
            let scope = &modules[target.0 as usize];
            if target != from && !scope.publics.contains(name) {
                return scope.names.get(name).copied();
            }
            None
        }
        _ => None,
    }
}

pub fn scalar_type(name: &str) -> Option<TyData> {
    Some(match name {
        "i8" => TyData::Int(IntTy::I8),
        "i16" => TyData::Int(IntTy::I16),
        "i32" => TyData::Int(IntTy::I32),
        "i64" => TyData::Int(IntTy::I64),
        "isize" => TyData::Int(IntTy::Isize),
        "u8" => TyData::Int(IntTy::U8),
        "u16" => TyData::Int(IntTy::U16),
        "u32" => TyData::Int(IntTy::U32),
        "u64" => TyData::Int(IntTy::U64),
        "usize" => TyData::Int(IntTy::Usize),
        "f32" => TyData::Float(FloatTy::F32),
        "f64" => TyData::Float(FloatTy::F64),
        "bool" => TyData::Bool,
        "Type" => TyData::Type,
        "c_handle" => TyData::Opaque(OpaqueKind::ForeignHandle),
        "AtomicI32" => TyData::Opaque(OpaqueKind::SyncCell(zil_ir::body::SyncCellKind::I32)),
        "AtomicI64" => TyData::Opaque(OpaqueKind::SyncCell(zil_ir::body::SyncCellKind::I64)),
        "AtomicUsize" => TyData::Opaque(OpaqueKind::SyncCell(zil_ir::body::SyncCellKind::Usize)),
        "TaskGroup" => TyData::Opaque(OpaqueKind::AsyncTaskGroup),
        _ => return None,
    })
}

fn qualify(mod_path: &str, name: &str) -> String {
    if mod_path.is_empty() {
        name.to_string()
    } else {
        format!("{mod_path}.{name}")
    }
}

/// Builds the item table of a program (one or more modules) and collects
/// every declaration.
pub fn collect_program<'a>(
    inputs: &[ModuleInput<'a>],
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
) -> Items<'a> {
    let mut items = Items {
        modules: Vec::with_capacity(inputs.len()),
        mod_by_path: HashMap::new(),
        fns: Vec::new(),
        adts: Vec::new(),
        foreigns: Vec::new(),
        traits: Vec::new(),
        trait_impls: Vec::new(),
        inherent_impls: Vec::new(),
        adt_kinds: Vec::new(),
        adt_names: Vec::new(),
        adt_scope_addrs: Vec::new(),
        adt_implicit_scope: Vec::new(),
        consts: Vec::new(),
    };
    for (i, inp) in inputs.iter().enumerate() {
        let idx = ModIdx(i as u32);
        items.modules.push(ModuleScope {
            path: inp.path.clone(),
            names: HashMap::new(),
            publics: HashSet::new(),
            imports: HashMap::new(),
            import_paths: HashMap::new(),
            strict_imports: inp.resolved_imports.is_some(),
            type_aliases: Vec::new(),
            type_alias_spans: Vec::new(),
            const_u32: HashMap::new(),
        });
        if !inp.path.is_empty() {
            items.mod_by_path.insert(inp.path.clone(), idx);
        }
    }

    // Built-in prelude ADTs:
    //   AdtRef(0): `enum Option<T> { None, Some(T) }`
    //   AdtRef(1): `enum DynCreateError { Allocation }`
    //   AdtRef(2): `enum MutexCreateError { Allocation }`
    //   AdtRef(3): `enum MemoryOrder { Relaxed, Acquire, Release, AcqRel, SeqCst }`
    //   AdtRef(4): `struct AllocError<T> { pub value: T }`
    let option_adt = AdtRef(0);
    items.adt_kinds.push(AdtKind::Enum);
    let option_t = types.intern(TyData::Param(0));
    items.adts.push(AdtDecl {
        name: "Option".to_string(),
        kind: AdtKind::Enum,
        generics: vec!["T".to_string()],
        generic_bounds: vec![GenericInfo {
            name: "T".to_string(),
            copy: false,
            maybe_linear: true,
            send: false,
            share: false,
            traits: Vec::new(),
            callable: None,
            const_ty: None,
        }],
        maybe_linear_params: vec![true],
        region_params: 0,
        variants: vec![
            VariantDecl {
                name: "None".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
            VariantDecl {
                name: "Some".to_string(),
                shape: VariantShape::Tuple,
                fields: vec![FieldDecl {
                    name: "0".to_string(),
                    ty: option_t,
                    default: None,
                    public: true,
                    span: None,
                    self_pool_field: None,
                }],
            },
        ],
        module: ModIdx(0),
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        implicit_scope_param: false,
        min_align: None,
        must_use: None,
        span: Span::default(),
    });
    let dyn_create_error_adt = AdtRef(1);
    items.adt_kinds.push(AdtKind::Enum);
    items.adts.push(AdtDecl {
        name: "DynCreateError".to_string(),
        kind: AdtKind::Enum,
        generics: Vec::new(),
        generic_bounds: Vec::new(),
        maybe_linear_params: Vec::new(),
        region_params: 0,
        variants: vec![VariantDecl {
            name: "Allocation".to_string(),
            shape: VariantShape::Unit,
            fields: Vec::new(),
        }],
        module: ModIdx(0),
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        implicit_scope_param: false,
        min_align: None,
        must_use: None,
        span: Span::default(),
    });
    let mutex_create_error_adt = MUTEX_CREATE_ERROR_ADT;
    items.adt_kinds.push(AdtKind::Enum);
    items.adts.push(AdtDecl {
        name: "MutexCreateError".to_string(),
        kind: AdtKind::Enum,
        generics: Vec::new(),
        generic_bounds: Vec::new(),
        maybe_linear_params: Vec::new(),
        region_params: 0,
        variants: vec![VariantDecl {
            name: "Allocation".to_string(),
            shape: VariantShape::Unit,
            fields: Vec::new(),
        }],
        module: ModIdx(0),
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        implicit_scope_param: false,
        min_align: None,
        must_use: None,
        span: Span::default(),
    });
    let memory_order_adt = AdtRef(3);
    items.adt_kinds.push(AdtKind::Enum);
    items.adts.push(AdtDecl {
        name: "MemoryOrder".to_string(),
        kind: AdtKind::Enum,
        generics: Vec::new(),
        generic_bounds: Vec::new(),
        maybe_linear_params: Vec::new(),
        region_params: 0,
        variants: vec![
            VariantDecl {
                name: "Relaxed".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
            VariantDecl {
                name: "Acquire".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
            VariantDecl {
                name: "Release".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
            VariantDecl {
                name: "AcqRel".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
            VariantDecl {
                name: "SeqCst".to_string(),
                shape: VariantShape::Unit,
                fields: Vec::new(),
            },
        ],
        module: ModIdx(0),
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        implicit_scope_param: false,
        min_align: None,
        must_use: None,
        span: Span::default(),
    });
    let alloc_error_adt = ALLOC_ERROR_ADT;
    items.adt_kinds.push(AdtKind::Record);
    items.adts.push(AdtDecl {
        name: "AllocError".to_string(),
        kind: AdtKind::Record,
        generics: vec!["T".to_string()],
        generic_bounds: vec![GenericInfo {
            name: "T".to_string(),
            copy: false,
            maybe_linear: true,
            send: false,
            share: false,
            traits: Vec::new(),
            callable: None,
            const_ty: None,
        }],
        maybe_linear_params: vec![true],
        region_params: 0,
        variants: vec![VariantDecl {
            name: "AllocError".to_string(),
            shape: VariantShape::Record,
            fields: vec![FieldDecl {
                name: "value".to_string(),
                ty: option_t,
                default: None,
                public: true,
                span: None,
                self_pool_field: None,
            }],
        }],
        module: ModIdx(0),
        methods: Vec::new(),
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        implicit_scope_param: false,
        min_align: None,
        must_use: None,
        span: Span::default(),
    });
    items.adt_names = items.adts.iter().map(|a| a.name.clone()).collect();
    items.adt_scope_addrs.resize(items.adt_kinds.len(), None);
    items
        .adt_implicit_scope
        .resize(items.adt_kinds.len(), false);

    // Pass 1: top-level names, ADT kinds and module imports.
    let mut adt_asts: Vec<(ModIdx, AdtAst<'a>)> = Vec::new();
    let mut fn_asts: Vec<(ModIdx, &'a [ast::Attribute], &'a ast::Function)> = Vec::new();
    type ForeignAstEntry<'x> = (
        ModIdx,
        &'x str,
        bool,
        &'x [ast::Attribute],
        &'x ast::Function,
        Span,
    );
    let mut foreign_asts: Vec<ForeignAstEntry<'a>> = Vec::new();
    let mut impl_asts: Vec<(ModIdx, &'a ast::ImplBlock, Span)> = Vec::new();
    let mut trait_asts: Vec<(ModIdx, &'a ast::TraitDecl, Span)> = Vec::new();
    let mut alias_asts: Vec<(ModIdx, u32, &'a ast::TypeAlias, Span)> = Vec::new();
    let mut const_asts: Vec<(ModIdx, ConstRef, &'a ast::ConstDecl, Span)> = Vec::new();

    for (m_i, inp) in inputs.iter().enumerate() {
        let mid = ModIdx(m_i as u32);
        for item in &inp.ast.items {
            let (name, r) = match &item.kind {
                ast::ItemKind::Import(imp) => {
                    if imp.syntax {
                        diags.push(diag::unsupported("syntax imports", item.span));
                        continue;
                    }
                    let target_path = imp.path.join(".");
                    let alias = imp
                        .alias
                        .clone()
                        .or_else(|| imp.path.last().cloned())
                        .unwrap_or_default();
                    let target_mod = if let Some(edges) = inp.resolved_imports {
                        edges
                            .iter()
                            .find(|e| e.alias == alias && e.written_path == target_path)
                            .and_then(|e| {
                                (e.target < inputs.len()).then_some(ModIdx(e.target as u32))
                            })
                    } else {
                        items.mod_by_path.get(&target_path).copied()
                    };
                    let Some(target_mod) = target_mod else {
                        diags.push(diag::error(
                            diag::NAME_UNRESOLVED,
                            item.span,
                            format!("unknown module `{target_path}`"),
                        ));
                        continue;
                    };
                    items.modules[m_i].imports.insert(alias, target_mod);
                    items.modules[m_i]
                        .import_paths
                        .insert(target_path, target_mod);
                    continue;
                }
                ast::ItemKind::Function(f) => {
                    fn_asts.push((mid, &item.attributes, f));
                    (&f.name, ItemRef::Fn(FnRef(fn_asts.len() as u32 - 1)))
                }
                ast::ItemKind::Aggregate(a) => {
                    let kind = match a.kind {
                        ast::AggregateKind::Struct => AdtKind::Record,
                    };
                    items.adt_kinds.push(kind);
                    items
                        .adt_names
                        .push(qualify(&items.modules[m_i].path, &a.name));
                    items
                        .adt_scope_addrs
                        .push(a.scope_addr.map(ast_scope_addr_to_ir));
                    items.adt_implicit_scope.push(false);
                    adt_asts.push((mid, AdtAst::Aggregate(a, &item.attributes, item.span)));
                    (
                        &a.name,
                        ItemRef::Adt(AdtRef(items.adt_kinds.len() as u32 - 1)),
                    )
                }
                ast::ItemKind::Enum(e) => {
                    items.adt_kinds.push(AdtKind::Enum);
                    items
                        .adt_names
                        .push(qualify(&items.modules[m_i].path, &e.name));
                    items.adt_scope_addrs.push(None);
                    items.adt_implicit_scope.push(false);
                    adt_asts.push((mid, AdtAst::Enum(e, &item.attributes, item.span)));
                    (
                        &e.name,
                        ItemRef::Adt(AdtRef(items.adt_kinds.len() as u32 - 1)),
                    )
                }
                ast::ItemKind::Extern {
                    abi,
                    trusted,
                    function,
                } => {
                    foreign_asts.push((
                        mid,
                        abi.as_str(),
                        *trusted,
                        &item.attributes,
                        function,
                        item.span,
                    ));
                    (
                        &function.name,
                        ItemRef::Foreign(ForeignRef(foreign_asts.len() as u32 - 1)),
                    )
                }
                ast::ItemKind::Impl(imp) => {
                    impl_asts.push((mid, imp, item.span));
                    continue;
                }
                ast::ItemKind::Trait(tr) => {
                    if let Some(repl) = legacy_trait_replacement(&tr.name) {
                        diags.push(diag::error(
                            diag::GENERIC_BOUND,
                            item.span,
                            format!(
                                "legacy trait `{}` has been renamed; `{repl}` is a compiler-derived capability trait and cannot be declared",
                                tr.name
                            ),
                        ));
                        continue;
                    }
                    if is_reserved_capability_trait(&tr.name) {
                        diags.push(diag::error(
                            diag::GENERIC_BOUND,
                            item.span,
                            format!(
                                "`{}` is a compiler-derived capability trait and cannot be declared",
                                tr.name
                            ),
                        ));
                        continue;
                    }
                    trait_asts.push((mid, tr, item.span));
                    (
                        &tr.name,
                        ItemRef::Trait(TraitRef(trait_asts.len() as u32 - 1)),
                    )
                }
                ast::ItemKind::TypeAlias(ta) => {
                    let arity = ta
                        .generics
                        .iter()
                        .filter(|g| matches!(g.kind, ast::GenericParamKind::Type(_)))
                        .count();
                    let ta_idx = items.modules[m_i].type_aliases.len() as u32;
                    items.modules[m_i].type_aliases.push((arity, types.error()));
                    items.modules[m_i].type_alias_spans.push(item.span);
                    alias_asts.push((mid, ta_idx, ta, item.span));
                    (&ta.name, ItemRef::TypeAlias(mid, ta_idx))
                }
                ast::ItemKind::Const(c) => {
                    let cid = ConstRef(items.consts.len() as u32);
                    items.consts.push(ConstDeclInfo {
                        module: mid,
                        name: c.name.clone(),
                        ty: None,
                        value: c.value.as_ref(),
                        span: item.span,
                    });
                    const_asts.push((mid, cid, c, item.span));
                    (&c.name, ItemRef::Const(cid))
                }
                ast::ItemKind::Meta(
                    ast::MetaItem::Spec { .. }
                    | ast::MetaItem::Proof { .. }
                    | ast::MetaItem::Formal(_),
                ) => {
                    continue;
                }
                ast::ItemKind::Meta(
                    ast::MetaItem::If { .. } | ast::MetaItem::For { .. } | ast::MetaItem::Emit(_),
                ) => {
                    diags.push(diag::unsupported("meta items", item.span));
                    continue;
                }
            };
            if name == "Some" || name == "None" {
                diags.push(diag::error(
                    diag::NAME_DUPLICATE,
                    item.span,
                    format!(
                        "cannot declare `{name}`; `Some` and `None` are pre-imported `Option` constructors (use a different name, or qualify enum variants as `E.{name}`)"
                    ),
                ));
            } else if items.modules[m_i].names.insert(name.clone(), r).is_some() {
                diags.push(diag::error(
                    diag::NAME_DUPLICATE,
                    item.span,
                    format!("`{name}` is declared more than once"),
                ));
            }
            if item.public {
                items.modules[m_i].publics.insert(name.clone());
            }
        }
        items.modules[m_i]
            .names
            .entry("Option".to_string())
            .or_insert(ItemRef::Adt(option_adt));
        items.modules[m_i]
            .names
            .entry("DynCreateError".to_string())
            .or_insert(ItemRef::Adt(dyn_create_error_adt));
        items.modules[m_i]
            .names
            .entry("MutexCreateError".to_string())
            .or_insert(ItemRef::Adt(mutex_create_error_adt));
        items.modules[m_i]
            .names
            .entry("MemoryOrder".to_string())
            .or_insert(ItemRef::Adt(memory_order_adt));
        items.modules[m_i]
            .names
            .entry("AllocError".to_string())
            .or_insert(ItemRef::Adt(alloc_error_adt));
    }

    // Pass 1a-scope: fixed-point detection of ordinary structs/enums carrying an
    // implicit scope parameter (`struct Node { next: Node@? }` -> `Node<@r>`, `zil_scope.md §3.1`).
    {
        let prelude_count = items.adts.len();
        loop {
            let mut changed = false;
            for (idx, &(mid, item)) in adt_asts.iter().enumerate() {
                let adt_idx = prelude_count + idx;
                if items.adt_scope_addrs[adt_idx].is_some() || items.adt_implicit_scope[adt_idx] {
                    continue;
                }
                let needs = match item {
                    AdtAst::Aggregate(a, _, _) => a.fields.iter().any(|f| {
                        type_ast_needs_implicit_scope(
                            &f.ty,
                            mid,
                            &items.modules,
                            &items.mod_by_path,
                            &items.adt_implicit_scope,
                        )
                    }),
                    AdtAst::Enum(e, _, _) => e.variants.iter().any(|v| match &v.fields {
                        ast::VariantFields::Unit => false,
                        ast::VariantFields::Tuple(fs) => fs.iter().any(|f| {
                            type_ast_needs_implicit_scope(
                                &f.ty,
                                mid,
                                &items.modules,
                                &items.mod_by_path,
                                &items.adt_implicit_scope,
                            )
                        }),
                        ast::VariantFields::Record(fs) => fs.iter().any(|f| {
                            type_ast_needs_implicit_scope(
                                &f.ty,
                                mid,
                                &items.modules,
                                &items.mod_by_path,
                                &items.adt_implicit_scope,
                            )
                        }),
                    }),
                };
                if needs {
                    items.adt_implicit_scope[adt_idx] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Pass 1a: evaluate integer const items for fixed array lengths `[T; N]`.
    let max_const_passes = const_asts.len().max(1);
    for _ in 0..max_const_passes {
        let mut progress = false;
        for &(mid, _, c, _) in &const_asts {
            if items.modules[mid.0 as usize]
                .const_u32
                .contains_key(&c.name)
            {
                continue;
            }
            if let Some(expr) = &c.value
                && let Some(val) = eval_const_u32(expr, mid, &items.modules, &items.mod_by_path)
            {
                items.modules[mid.0 as usize]
                    .const_u32
                    .insert(c.name.clone(), val);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }

    // Pass 1b: resolve type aliases (fixed-point loop for chained aliases).
    let max_passes = alias_asts.len().max(1);
    let mut alias_resolved = vec![false; alias_asts.len()];
    for pass in 0..max_passes {
        let mut progress = false;
        for (i, &(mid, ta_idx, ta, span)) in alias_asts.iter().enumerate() {
            if alias_resolved[i] {
                continue;
            }
            let Some(val_ast) = &ta.value else {
                diags.push(diag::error(
                    diag::NAME_UNRESOLVED,
                    span,
                    format!("type alias `{}` requires a target type", ta.name),
                ));
                alias_resolved[i] = true;
                continue;
            };
            let gen_names: Vec<String> = ta
                .generics
                .iter()
                .filter(|g| matches!(g.kind, ast::GenericParamKind::Type(_)))
                .map(|g| g.name.clone())
                .collect();
            let lt_names: Vec<String> = ta
                .generics
                .iter()
                .filter(|g| g.kind == ast::GenericParamKind::Scope)
                .map(|g| g.name.clone())
                .collect();
            match resolve_type_full(
                val_ast,
                mid,
                &gen_names,
                &lt_names,
                &items.modules,
                &items.mod_by_path,
                &items.adt_kinds,
                &items.adt_implicit_scope,
                None,
                None,
                None,
                &[],
                types,
            ) {
                Ok(ty) => {
                    if *types.data(ty) != TyData::Error {
                        items.modules[mid.0 as usize].type_aliases[ta_idx as usize].1 = ty;
                        alias_resolved[i] = true;
                        progress = true;
                    } else if pass + 1 == max_passes {
                        diags.push(diag::error(
                            diag::NAME_UNRESOLVED,
                            span,
                            format!("cyclic or unresolved type alias `{}`", ta.name),
                        ));
                        alias_resolved[i] = true;
                    }
                }
                Err(d) => {
                    if pass + 1 == max_passes {
                        diags.push(d);
                        alias_resolved[i] = true;
                    }
                }
            }
        }
        if !progress {
            break;
        }
    }

    // Pass 2: declarations. Collect traits first so function/ADT generic bounds can reference them.
    for (ti, (mid, tr, span)) in trait_asts.into_iter().enumerate() {
        let decl = collect_trait(
            TraitRef(ti as u32),
            mid,
            tr,
            span,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adt_names,
            types,
            diags,
        );
        items.traits.push(decl);
    }
    check_supertrait_cycles(&items.traits, diags);
    let mut adt_method_asts: Vec<(ModIdx, AdtRef, &'a ast::Aggregate)> = Vec::new();
    let mut agg_field_asts: Vec<(AdtRef, &'a ast::Aggregate)> = Vec::new();
    for (mid, item) in adt_asts {
        let adt_ref = AdtRef(items.adts.len() as u32);
        if let AdtAst::Aggregate(agg, _, _) = item {
            agg_field_asts.push((adt_ref, agg));
            if !agg.methods.is_empty() {
                adt_method_asts.push((mid, adt_ref, agg));
            }
        }
        let decl = collect_adt(
            mid,
            adt_ref,
            item,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adt_implicit_scope,
            types,
            diags,
        );
        items.adts.push(decl);
    }
    validate_sibling_field_borrows(&agg_field_asts, &items.adts, types, diags);
    for (fi, (mid, attrs, f)) in fn_asts.into_iter().enumerate() {
        let decl = collect_fn(
            mid,
            FnRef(fi as u32),
            attrs,
            f,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adt_implicit_scope,
            &items.adts,
            types,
            diags,
        );
        items.fns.push(decl);
    }
    for (mid, abi, trusted, attrs, f, span) in foreign_asts {
        let decl = collect_foreign(
            mid,
            abi,
            trusted,
            attrs,
            f,
            span,
            &items.modules,
            &items.mod_by_path,
            &items.adt_kinds,
            &items.adts,
            types,
            diags,
        );
        items.foreigns.push(decl);
    }
    for (mid, cid, c, _) in const_asts {
        if let Some(ty_ast) = &c.ty {
            let resolved = resolve_type(ty_ast, mid, &[], &[], &items, types);
            match resolved {
                Ok(ty) => items.consts[cid.0 as usize].ty = Some(ty),
                Err(d) => diags.push(d),
            }
        }
    }
    for (mid, adt_ref, agg) in adt_method_asts {
        collect_adt_methods(mid, adt_ref, agg, &mut items, types, diags);
    }
    for (mid, imp, span) in impl_asts {
        collect_impl(mid, imp, span, &mut items, types, diags);
    }
    propagate_implied_bounds(&mut items, types, diags);
    check_trait_impl_supertraits(&items, types, diags);
    check_trait_impl_method_signatures(&items, types, diags);
    compute_fn_placing_scopes(&mut items, types);
    compute_fn_task_scopes(&mut items, types);
    items
}
