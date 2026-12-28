//! Opt-in semantic query index for editor navigation and type inspection (E7).
//!
//! Design invariants:
//! - Strictly opt-in: ordinary compilation (`lower_program*`) never builds or
//!   allocates a [`SemanticIndex`], preserving zero overhead on `check`/`build`.
//! - Partial-error resilience: uses `items::collect_program` and tolerant
//!   per-function inference (`infer::infer_fn_tolerant`) so navigation and hover
//!   remain available even when a module or function contains local type errors.
//! - Never grants safety admission: this index holds unverified semantic/type
//!   information only and is strictly separate from `zil_check::VerifiedModule`.
//! - Stable, collision-free [`SymbolId`]: distinguishes cross-module items,
//!   same-name declarations across different kinds/owners, and lexically
//!   shadowed local bindings.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use zil_base::{
    CancellationToken, Diagnostic, FileId, Fingerprint, FingerprintBuilder, Phase, Span,
};
use zil_ir::body::{AdtKind, ClosureKind, FloatTy, IntTy, ScopeAddr, SyncCellKind};
use zil_syntax::ast;

use crate::build::{
    MonoClosureKey, MonoFnKey, canonicalize_mono_closure_key, canonicalize_mono_fn_key,
    close_ty_in_scope_ctx, resolve_call_scope_context,
};
use crate::items::{AdtDecl, FnDecl, ItemRef, Items, ModIdx};
use crate::semantic_completion::{
    AdtCompletionCatalog, CompletionCatalog, CompletionItemRecord, CompletionResult,
    CompletionTrigger, CompletionUnavailableReason, CompletionVisibility, FnCompletionData,
    ImportCompletionEntry, LocalScopeBinding, MemberAccessSite, MemberCompletionTarget,
    dedup_local_bindings, query_completion,
};
use crate::thir::{Expr, ExprKind, FnRef, LocalId, Pat, PatKind, ScopeTarget, Stmt, ThirFn};
use crate::ty::{AdtRef, ClosureRef, OpaqueKind, ScopeAddrSpec, TraitRef, Ty, TyData, Types};
use crate::{Limits, ModuleInput, infer, items, observed};

/// Input module passed into [`build_semantic_index`].
pub struct SemanticModuleInput<'a> {
    pub path: String,
    pub file_id: FileId,
    pub text: &'a str,
    pub ast: &'a ast::Module,
    pub name_spans: &'a zil_syntax::SyntaxNameSpans,
}

/// Kind of symbol represented by a [`SymbolId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymbolKind {
    Module,
    Import,
    Function,
    Method,
    ForeignFunction,
    Struct,
    Enum,
    EnumVariant,
    Field,
    Trait,
    TypeAlias,
    Const,
    Param,
    Local,
    GenericParam,
}

/// Stable, collision-free symbol identity across modules, item kinds,
/// method/field containers, and lexically shadowed local scopes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolId {
    /// Canonical dot-separated module path (`""` for entry module).
    pub module_path: String,
    pub kind: SymbolKind,
    /// Canonical item path within the module (e.g. `"Point"`, `"Point::sum"`,
    /// `"Point.x"`, `"Color::Red"`, `"main"`, `"main::x"`).
    pub qualified_name: String,
    /// Disambiguator for lexical shadowing / local bindings (`0` for unique
    /// module-level items; deterministic non-span-dependent value for collisions/locals).
    pub disambiguator: u64,
}

/// Source location of a symbol declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolLocation {
    pub file: FileId,
    /// Full declaration range (e.g. entire `fn ... { ... }` or `struct ...`).
    pub full_span: Span,
    /// Tight identifier span for cursor placement (`targetSelectionRange`).
    pub selection_span: Span,
}

/// Concrete generic instantiation recorded at a call, method, type, or ADT site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenericInstantiation {
    /// Declared generic parameter names (`["T", "U"]`).
    pub param_names: Vec<String>,
    /// Concrete inferred or explicit type arguments formatted in ZIL syntax.
    pub type_args: Vec<String>,
}

/// Metadata stored for every declared symbol in [`SemanticIndex`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolRecord {
    pub id: SymbolId,
    pub name: String,
    pub location: SymbolLocation,
    /// Formatted declaration signature / headline (e.g. `fn add(x: i32) -> i32`).
    pub label: String,
    /// Formatted ZIL type of the symbol (e.g. `i32`, `fn(i32) -> i32`, `struct Point`).
    pub ty: String,
    /// Optional container/owner label (e.g. `"module model"`, `"struct Point"`).
    pub container: Option<String>,
    pub mutable: bool,
}

/// Result of [`SemanticIndex::definition_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionResult {
    /// Span of the queried reference or declaration identifier (`originSelectionRange`).
    pub origin_span: Span,
    pub symbol: SymbolId,
    pub target: SymbolLocation,
    pub instantiation: Option<GenericInstantiation>,
}

/// Result of [`SemanticIndex::type_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeQueryResult {
    pub span: Span,
    pub ty: String,
    pub signature: Option<String>,
    pub instantiation: Option<GenericInstantiation>,
    pub is_error: bool,
}

/// Result of [`SemanticIndex::hover_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverResult {
    pub span: Span,
    pub symbol: Option<SymbolId>,
    pub label: String,
    pub ty: String,
    pub instantiation: Option<GenericInstantiation>,
    pub definition: Option<SymbolLocation>,
    pub container: Option<String>,
}

/// Semantic classification of a reference occurrence for safe refactoring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReferenceKind {
    Normal,
    /// Shorthand record literal or pattern field (`Point { x }`) acting as the field name.
    ShorthandFieldPun,
    /// Shorthand record literal or pattern field (`Point { x }`) acting as the local variable.
    ShorthandLocalPun,
    /// Desugared or synthetic reference (e.g. operator call) that must not be text-renamed.
    Synthetic,
}

/// One semantic occurrence (declaration or reference) returned by [`SemanticIndex::references_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticReference {
    pub file: FileId,
    pub span: Span,
    pub symbol: SymbolId,
    pub is_declaration: bool,
    pub ref_kind: ReferenceKind,
}

/// Resolved target symbol at a cursor offset for references and safe rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSymbolTarget {
    pub origin_span: Span,
    pub canonical_symbol: SymbolId,
    pub record: SymbolRecord,
    /// All equivalent symbols in the same rename/reference group (e.g., a trait method
    /// together with all of its `impl Trait for T` implementations).
    pub group_symbols: Vec<SymbolId>,
    pub is_declaration: bool,
    pub ref_kind: ReferenceKind,
}

/// One visible local or parameter binding resolved from THIR scopes at a byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleLocalBinding {
    pub name: String,
    pub symbol: SymbolId,
    pub ty: String,
    pub adt_key: Option<String>,
    pub elem_adt_key: Option<String>,
    pub depth: u32,
    pub available_from: usize,
}

/// One imported module alias visible in a file (`import foo.bar [as alias];`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleImportAlias {
    pub alias: String,
    pub target_module_path: String,
    pub symbol: Option<SymbolId>,
}

/// One field, enum variant, or method member of an ADT exposed by [`SemanticIndex`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdtMemberInfo {
    pub name: String,
    pub kind: SymbolKind,
    pub symbol: SymbolId,
    pub ty: String,
    pub adt_key: Option<String>,
    pub elem_adt_key: Option<String>,
}

#[derive(Clone, Debug)]
struct ReferenceEntry {
    origin_span: Span,
    target: SymbolId,
    ty: String,
    signature: Option<String>,
    instantiation: Option<GenericInstantiation>,
    is_error: bool,
    ref_kind: ReferenceKind,
}

#[derive(Clone, Debug)]
struct TypedSpanEntry {
    span: Span,
    ty: String,
    signature: Option<String>,
    instantiation: Option<GenericInstantiation>,
    is_error: bool,
}

/// Arena-independent snapshot of `ScopeAddrSpec` (without transient inference variables).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BudgetScopeAddrSpec {
    Concrete(ScopeAddr),
    Param(u32),
}

/// Arena-independent snapshot of `OpaqueKind` for reachable instance budget checks (E7.10).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BudgetOpaqueKind {
    Mutex(Box<BudgetTy>),
    MutexGuard(Box<BudgetTy>),
    ForeignHandle,
    CVoid,
    ForeignCallback {
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
    },
    SyncCell(SyncCellKind),
    ScopeArena(BudgetScopeAddrSpec),
    Pool(Box<BudgetTy>),
    PoolKey(Option<u32>),
    Cell(Box<BudgetTy>),
    Vec(Box<BudgetTy>),
    VecIntoIter(Box<BudgetTy>),
    AsyncTaskScope(Option<u32>),
    AsyncTask {
        region: Option<u32>,
        result: Box<BudgetTy>,
    },
    AsyncTaskGroup,
    AsyncTaskReservation {
        region: Option<u32>,
        target_fn: FnRef,
        type_args: Vec<BudgetTy>,
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
    },
}

/// Arena-independent snapshot of a typeck `Ty` used to replay exact reachable
/// monomorphic instance edges across reused [`FnSemanticFragment`]s (E7.10).
///
/// Only re-interned when `FnSemanticFragment::item_table_fp` matches the current
/// `Items` table, guaranteeing 1-to-1 identity of `AdtRef`, `FnRef`, and `TraitRef`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BudgetTy {
    Unit,
    Bool,
    Never,
    Int(IntTy),
    Float(FloatTy),
    Adt {
        adt: AdtRef,
        args: Vec<BudgetTy>,
        regions: Vec<Option<u32>>,
        scope_addrs: Vec<BudgetScopeAddrSpec>,
    },
    Tuple(Vec<BudgetTy>),
    Union {
        members: Vec<BudgetTy>,
        dedup: bool,
    },
    Array {
        element: Box<BudgetTy>,
        length: u32,
    },
    Slice(Box<BudgetTy>),
    Ref {
        region: Option<u32>,
        mutable: bool,
        pointee: Box<BudgetTy>,
    },
    ScopePtr {
        scope: Option<u32>,
        addr: BudgetScopeAddrSpec,
        pointee: Box<BudgetTy>,
    },
    RawPtr {
        write: bool,
        pointee: Box<BudgetTy>,
    },
    Opaque(BudgetOpaqueKind),
    ErrorUnion {
        ok: Box<BudgetTy>,
        err: Box<BudgetTy>,
    },
    FnPtr {
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
        requires_trust: bool,
        sync_only: bool,
    },
    Closure {
        owner: FnRef,
        id: ClosureRef,
        owner_args: Vec<BudgetTy>,
        owner_scope_addrs: Vec<ScopeAddr>,
        owner_scope_eq: Vec<u32>,
        kind: ClosureKind,
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
    },
    ImplCallable {
        owner: FnRef,
        owner_args: Vec<BudgetTy>,
        owner_scope_addrs: Vec<ScopeAddr>,
        owner_scope_eq: Vec<u32>,
        kind: ClosureKind,
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
    },
    OpaqueReturn {
        owner: FnRef,
        owner_args: Vec<BudgetTy>,
    },
    Dyn {
        trait_ref: TraitRef,
        trait_args: Vec<BudgetTy>,
        trait_regions: Vec<Option<u32>>,
        assoc_bindings: Vec<(String, BudgetTy)>,
    },
    DynCallable {
        kind: ClosureKind,
        params: Vec<BudgetTy>,
        result: Box<BudgetTy>,
    },
    BoxDyn {
        trait_ref: TraitRef,
        trait_args: Vec<BudgetTy>,
        trait_regions: Vec<Option<u32>>,
        assoc_bindings: Vec<(String, BudgetTy)>,
        context: Option<Box<BudgetTy>>,
    },
    Param(u32),
    SelfParam,
    Assoc {
        base: Box<BudgetTy>,
        trait_ref: Option<TraitRef>,
        name: String,
    },
    ArrayConst {
        element: Box<BudgetTy>,
        length: Box<BudgetTy>,
    },
    ConstParam(u32),
    ConstU32(u32),
    Type,
}

/// Reachable monomorphic function-instance edge recorded from a function's THIR body
/// (including nested closure bodies) so reused [`FnSemanticFragment`]s preserve exact
/// `limits.instances` reachability without re-inferring unchanged functions (E7.10).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BudgetEdgeKind {
    FnCall {
        callee: FnRef,
        type_args: Vec<BudgetTy>,
        /// Populated only when `callee` declares scope/region parameters (`region_params`),
        /// preserving exact call-site domain addressing and aliasing provenance across
        /// reused `FnSemanticFragment`s (E7.10).
        arg_tys: Vec<BudgetTy>,
        scope_addrs: Vec<BudgetScopeAddrSpec>,
        scope_args: Vec<(u32, ScopeTarget)>,
        scope_alias_unknown: Vec<u32>,
    },
    TraitCall {
        trait_ref: TraitRef,
        trait_args: Vec<BudgetTy>,
        method_args: Vec<BudgetTy>,
        self_ty: BudgetTy,
        method: String,
    },
    ClosureFnRef {
        closure_id: u32,
    },
    UnsizeDyn {
        concrete_ty: BudgetTy,
        dyn_ty: BudgetTy,
    },
}

#[derive(Clone, Debug)]
struct BudgetEdge {
    kind: BudgetEdgeKind,
    /// Byte offsets relative to the owning function's `fn_span.start`.
    rel_start: usize,
    rel_end: usize,
}

impl BudgetEdge {
    fn span_in(&self, fn_span: Span) -> Span {
        let start = fn_span.start.saturating_add(self.rel_start);
        let end = fn_span.start.saturating_add(self.rel_end);
        Span::new(fn_span.file, start, end)
    }
}

type ExtractedBudgetEdges = (Arc<[BudgetEdge]>, bool);

/// Immutable per-function semantic fragment enabling O(dirty functions) incremental
/// updates of [`SemanticIndex`] without re-inferring or re-walking unchanged functions (E7.6).
#[derive(Clone, Debug)]
struct FnSemanticFragment {
    file_id: FileId,
    fn_span: Span,
    runtime_ast_fp: Fingerprint,
    fn_text_fp: Fingerprint,
    item_table_fp: Fingerprint,
    had_error: bool,
    budget_deps_complete: bool,
    instance_deps: Arc<[BudgetEdge]>,
    local_symbols: BTreeMap<SymbolId, SymbolRecord>,
    decls: Vec<(Span, SymbolId)>,
    refs: Vec<ReferenceEntry>,
    types: Vec<TypedSpanEntry>,
    completion: FnCompletionData,
}

impl FnSemanticFragment {
    fn new(
        file_id: FileId,
        fn_span: Span,
        runtime_ast_fp: Fingerprint,
        fn_text_fp: Fingerprint,
        item_table_fp: Fingerprint,
        had_error: bool,
    ) -> Self {
        Self {
            file_id,
            fn_span,
            runtime_ast_fp,
            fn_text_fp,
            item_table_fp,
            had_error,
            budget_deps_complete: false,
            instance_deps: Arc::from([]),
            local_symbols: BTreeMap::new(),
            decls: Vec::new(),
            refs: Vec::new(),
            types: Vec::new(),
            completion: FnCompletionData::default(),
        }
    }

    fn finalize(&mut self) {
        self.decls.sort_by_key(|(sp, _)| (sp.start, sp.end));
        self.decls.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        self.refs
            .sort_by_key(|r| (r.origin_span.start, r.origin_span.end));
        self.types.sort_by_key(|t| (t.span.start, t.span.end));
        self.completion.finalize();
    }

    /// Returns a span-shifted copy when `fn_span` moved within a file (or across
    /// `FileId`s) while `fn_text_fp` remained byte-for-byte identical.
    fn shifted(&self, new_file: FileId, new_fn_span: Span) -> Self {
        let delta = (new_fn_span.start as isize) - (self.fn_span.start as isize);
        let old_file = self.file_id;
        let map_sp = |sp: Span| shift_span(sp, old_file, new_file, delta);
        let local_symbols = self
            .local_symbols
            .iter()
            .map(|(k, v)| {
                let mut rec = v.clone();
                if rec.location.file == old_file {
                    rec.location.file = new_file;
                }
                rec.location.full_span = map_sp(rec.location.full_span);
                rec.location.selection_span = map_sp(rec.location.selection_span);
                (k.clone(), rec)
            })
            .collect();
        let decls = self
            .decls
            .iter()
            .map(|(sp, id)| (map_sp(*sp), id.clone()))
            .collect();
        let refs = self
            .refs
            .iter()
            .map(|r| {
                let mut out = r.clone();
                out.origin_span = map_sp(out.origin_span);
                out
            })
            .collect();
        let types = self
            .types
            .iter()
            .map(|t| {
                let mut out = t.clone();
                out.span = map_sp(out.span);
                out
            })
            .collect();
        let completion = self.completion.shifted(old_file, new_file, delta);
        Self {
            file_id: new_file,
            fn_span: new_fn_span,
            runtime_ast_fp: self.runtime_ast_fp,
            fn_text_fp: self.fn_text_fp,
            item_table_fp: self.item_table_fp,
            had_error: self.had_error,
            budget_deps_complete: self.budget_deps_complete,
            instance_deps: Arc::clone(&self.instance_deps),
            local_symbols,
            decls,
            refs,
            types,
            completion,
        }
    }
}

pub(crate) fn shift_span(sp: Span, old_file: FileId, new_file: FileId, delta: isize) -> Span {
    if sp.file != old_file {
        return sp;
    }
    let start = sp.start.checked_add_signed(delta).unwrap_or(sp.start);
    let end = sp.end.checked_add_signed(delta).unwrap_or(sp.end);
    Span::new(new_file, start, end)
}

/// Read-only semantic query index built over a frozen set of parsed modules.
///
/// Immutable, `Send + Sync`, and reusable across arbitrary numbers of
/// `definition_at`, `type_at`, `hover_at`, and `complete_at` queries without recompilation.
#[derive(Clone, Debug, Default)]
pub struct SemanticIndex {
    top_symbols: BTreeMap<SymbolId, SymbolRecord>,
    top_decls_by_file: BTreeMap<FileId, Vec<(Span, SymbolId)>>,
    top_refs_by_file: BTreeMap<FileId, Vec<ReferenceEntry>>,
    fn_fragments: BTreeMap<String, Arc<FnSemanticFragment>>,
    fn_fragments_by_file: BTreeMap<FileId, Vec<Arc<FnSemanticFragment>>>,
    /// Maps each `impl Trait for T` method `SymbolId` to its canonical `trait Trait` method `SymbolId`.
    trait_method_links: BTreeMap<SymbolId, SymbolId>,
    /// Maps each explicit `import a.b as m` `SymbolKind::Import` alias to its target `SymbolKind::Module`.
    import_alias_targets: BTreeMap<SymbolId, SymbolId>,
    completion_catalog: CompletionCatalog,
    program_sigs_fp: Fingerprint,
    /// Exact count of functions whose `FnSemanticFragment` was reused without rebuilding.
    pub reused_fn_fragments: usize,
    /// Exact count of functions whose `FnSemanticFragment` was newly built.
    pub rebuilt_fn_fragments: usize,
    /// Exact count of functions inferred via `infer_fn_tolerant` during direct build.
    pub tolerant_inferred_fns: usize,
    /// Diagnostics collected during item collection and tolerant type inference.
    pub diagnostics: Vec<Diagnostic>,
    /// True iff item collection and tolerant inference produced zero errors.
    pub is_type_clean: bool,
}

impl SemanticIndex {
    /// Evaluates semantic completion at `(file, byte_offset)` using this frozen index
    /// without re-parsing, re-typechecking, or running Layer-1 verification (E8-B).
    pub fn complete_at(
        &self,
        file: FileId,
        text: &str,
        byte_offset: usize,
        trigger: CompletionTrigger,
        max_items: Option<usize>,
    ) -> Result<CompletionResult, CompletionUnavailableReason> {
        let frags = self.frags_at(file, byte_offset);
        let enclosing: Vec<&FnCompletionData> = frags.iter().map(|f| &f.completion).collect();
        query_completion(
            &self.completion_catalog,
            &self.top_symbols,
            &enclosing,
            file,
            text,
            byte_offset,
            trigger,
            max_items,
        )
    }

    pub fn symbol_info(&self, id: &SymbolId) -> Option<&SymbolRecord> {
        if let Some(rec) = self.top_symbols.get(id) {
            return Some(rec);
        }
        for frag in self.fn_fragments.values() {
            if let Some(rec) = frag.local_symbols.get(id) {
                return Some(rec);
            }
        }
        None
    }

    /// All module-level / item-level symbols recorded in this index.
    pub fn all_top_symbols(&self) -> &BTreeMap<SymbolId, SymbolRecord> {
        &self.top_symbols
    }

    /// All local / parameter / closure symbols declared in functions overlapping `(file, byte_offset)`.
    pub fn local_symbols_at(&self, file: FileId, byte_offset: usize) -> Vec<&SymbolRecord> {
        let mut out = Vec::new();
        for frag in self.frags_at(file, byte_offset) {
            out.extend(frag.local_symbols.values());
        }
        out
    }

    /// Maps an `impl Trait for T` method symbol to its canonical `trait Trait` method symbol.
    pub fn canonical_symbol(&self, id: &SymbolId) -> SymbolId {
        self.trait_method_links
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.clone())
    }

    /// Returns all equivalent symbols in the same rename/reference group (the canonical
    /// symbol plus any trait-impl methods linked to it).
    pub fn equivalent_symbols(&self, canonical: &SymbolId) -> Vec<SymbolId> {
        let canon = self.canonical_symbol(canonical);
        let mut group = vec![canon.clone()];
        for (impl_sym, trait_sym) in &self.trait_method_links {
            if trait_sym == &canon && !group.contains(impl_sym) {
                group.push(impl_sym.clone());
            }
        }
        group
    }

    /// If `id` is an explicit `import ... as alias` symbol, returns the imported module `SymbolId`.
    pub fn import_alias_target(&self, id: &SymbolId) -> Option<&SymbolId> {
        self.import_alias_targets.get(id)
    }

    pub fn symbol_count(&self) -> usize {
        self.top_symbols.len()
            + self
                .fn_fragments
                .values()
                .map(|f| f.local_symbols.len())
                .sum::<usize>()
    }

    /// Canonical dot-separated module path (`""` for entry module) for `file`.
    pub fn file_module_path(&self, file: FileId) -> Option<&str> {
        self.completion_catalog
            .file_module_path
            .get(&file)
            .map(String::as_str)
    }

    /// Returns the exact innermost visible lexical bindings (parameters, `let`,
    /// pattern, and closure bindings) at `(file, byte_offset)` using THIR scopes.
    pub fn visible_locals_at(
        &self,
        file: FileId,
        byte_offset: usize,
    ) -> BTreeMap<String, VisibleLocalBinding> {
        let mut out: BTreeMap<String, VisibleLocalBinding> = BTreeMap::new();
        for frag in self.frags_at(file, byte_offset) {
            for b in &frag.completion.local_bindings {
                if b.scope_span.file != file
                    || !span_contains_inclusive(b.scope_span, byte_offset)
                    || b.available_from > byte_offset
                {
                    continue;
                }
                let Some(sym) = &b.record.symbol else {
                    continue;
                };
                let replace = out.get(&b.record.name).is_none_or(|prev| {
                    (b.depth, b.available_from) > (prev.depth, prev.available_from)
                });
                if replace {
                    out.insert(
                        b.record.name.clone(),
                        VisibleLocalBinding {
                            name: b.record.name.clone(),
                            symbol: sym.clone(),
                            ty: b.record.ty.clone(),
                            adt_key: b.record.adt_key.clone(),
                            elem_adt_key: b.record.elem_adt_key.clone(),
                            depth: b.depth,
                            available_from: b.available_from,
                        },
                    );
                }
            }
        }
        out
    }

    /// Returns parameter bindings (including `self` for methods) declared on `fn_id`.
    pub fn fn_param_bindings(&self, fn_id: &SymbolId) -> BTreeMap<String, VisibleLocalBinding> {
        let mut out: BTreeMap<String, VisibleLocalBinding> = BTreeMap::new();
        let Some(rec) = self.top_symbols.get(fn_id) else {
            return out;
        };
        let Some(frags) = self.fn_fragments_by_file.get(&rec.location.file) else {
            return out;
        };
        let frag = frags
            .iter()
            .find(|f| f.fn_span == rec.location.full_span)
            .or_else(|| {
                frags
                    .iter()
                    .find(|f| span_contains_inclusive(f.fn_span, rec.location.selection_span.start))
            });
        let Some(frag) = frag else {
            return out;
        };
        for b in &frag.completion.local_bindings {
            if b.depth == 0
                && b.record.kind == SymbolKind::Param
                && let Some(sym) = &b.record.symbol
            {
                out.insert(
                    b.record.name.clone(),
                    VisibleLocalBinding {
                        name: b.record.name.clone(),
                        symbol: sym.clone(),
                        ty: b.record.ty.clone(),
                        adt_key: b.record.adt_key.clone(),
                        elem_adt_key: b.record.elem_adt_key.clone(),
                        depth: b.depth,
                        available_from: b.available_from,
                    },
                );
            }
        }
        // Fallback for declaration-only functions whose local_bindings list is empty
        // while `local_symbols` still records parameters.
        if out.is_empty() {
            for lrec in frag.local_symbols.values() {
                if lrec.id.kind == SymbolKind::Param {
                    out.insert(
                        lrec.name.clone(),
                        VisibleLocalBinding {
                            name: lrec.name.clone(),
                            symbol: lrec.id.clone(),
                            ty: lrec.ty.clone(),
                            adt_key: None,
                            elem_adt_key: None,
                            depth: 0,
                            available_from: lrec.location.selection_span.start,
                        },
                    );
                }
            }
        }
        out
    }

    /// Returns the canonical `(adt_key, elem_adt_key)` of the return type of `fn_id`.
    pub fn fn_result_adt_keys(&self, fn_id: &SymbolId) -> (Option<String>, Option<String>) {
        if let Some(items) = self.completion_catalog.module_items.get(&fn_id.module_path)
            && let Some(r) = items.iter().find(|r| r.symbol.as_ref() == Some(fn_id))
        {
            return (r.adt_key.clone(), r.elem_adt_key.clone());
        }
        for cat in self.completion_catalog.adt_members.values() {
            if let Some(r) = cat
                .methods
                .iter()
                .chain(&cat.generic_impl_methods)
                .find(|r| r.symbol.as_ref() == Some(fn_id))
            {
                return (r.adt_key.clone(), r.elem_adt_key.clone());
            }
        }
        // Fallback for trait method symbols: extract return type text from `fn(...) -> Ret`.
        if let Some(rec) = self.top_symbols.get(fn_id)
            && let Some(ret_ty) = extract_fn_type_return(&rec.ty)
            && let Some(key) = self.resolve_adt_key(&fn_id.module_path, rec.location.file, ret_ty)
        {
            return (Some(key), None);
        }
        (None, None)
    }

    /// Returns all imported module aliases visible in `file`.
    pub fn file_imports(&self, file: FileId) -> Vec<VisibleImportAlias> {
        let Some(entries) = self.completion_catalog.file_imports.get(&file) else {
            return Vec::new();
        };
        entries
            .iter()
            .map(|e| VisibleImportAlias {
                alias: e.alias.clone(),
                target_module_path: e.target_module_path.clone(),
                symbol: e.symbol.clone(),
            })
            .collect()
    }

    /// Resolves a module-level item by bare name, returning its symbol and ADT keys.
    pub fn module_item_info(
        &self,
        module_path: &str,
        name: &str,
    ) -> Option<(SymbolId, Option<String>, Option<String>)> {
        let items = self.completion_catalog.module_items.get(module_path)?;
        let r = items.iter().find(|r| r.name == name)?;
        let sym = r.symbol.clone()?;
        Some((sym, r.adt_key.clone(), r.elem_adt_key.clone()))
    }

    /// Resolves a source-level type string (e.g. `Counter`, `Counter^`, `model.Counter<i32>`)
    /// in `(current_module, file)` to its canonical ADT key (`"{mod_path}::{adt_name}"`).
    pub fn resolve_adt_key(
        &self,
        current_module: &str,
        file: FileId,
        ty_text: &str,
    ) -> Option<String> {
        self.resolve_adt_key_depth(current_module, file, ty_text, 0)
    }

    fn resolve_adt_key_depth(
        &self,
        current_module: &str,
        file: FileId,
        ty_text: &str,
        depth: usize,
    ) -> Option<String> {
        if depth >= 8 {
            return None;
        }
        let cleaned = strip_formal_type_wrappers(ty_text);
        if cleaned.is_empty() {
            return None;
        }
        if self.completion_catalog.adt_members.contains_key(cleaned) {
            return Some(cleaned.to_owned());
        }
        if let Some((prefix, bare)) = cleaned.rsplit_once('.') {
            let mut target_mod: Option<String> = None;
            if let Some(imports) = self.completion_catalog.file_imports.get(&file) {
                for imp in imports {
                    if imp.alias == prefix {
                        target_mod = Some(imp.target_module_path.clone());
                        break;
                    }
                    if let Some(rest) = prefix.strip_prefix(&format!("{}.", imp.alias)) {
                        target_mod = Some(if imp.target_module_path.is_empty() {
                            rest.to_owned()
                        } else {
                            format!("{}.{rest}", imp.target_module_path)
                        });
                        break;
                    }
                }
            }
            let mod_path = target_mod.unwrap_or_else(|| prefix.to_owned());
            let direct = format!("{mod_path}::{bare}");
            if self.completion_catalog.adt_members.contains_key(&direct) {
                return Some(direct);
            }
            if let Some((alias_mod, alias_file, alias_target)) =
                self.lookup_type_alias(&mod_path, bare)
            {
                return self.resolve_adt_key_depth(
                    &alias_mod,
                    alias_file,
                    &alias_target,
                    depth + 1,
                );
            }
            return None;
        }
        let direct = format!("{current_module}::{cleaned}");
        if self.completion_catalog.adt_members.contains_key(&direct) {
            return Some(direct);
        }
        if let Some((alias_mod, alias_file, alias_target)) =
            self.lookup_type_alias(current_module, cleaned)
        {
            return self.resolve_adt_key_depth(&alias_mod, alias_file, &alias_target, depth + 1);
        }
        None
    }

    fn lookup_type_alias(&self, module_path: &str, name: &str) -> Option<(String, FileId, String)> {
        for (id, rec) in &self.top_symbols {
            if id.module_path == module_path && id.kind == SymbolKind::TypeAlias && rec.name == name
            {
                return Some((id.module_path.clone(), rec.location.file, rec.ty.clone()));
            }
        }
        None
    }

    /// Returns the struct/enum [`SymbolId`] for a canonical ADT key (`"{mod_path}::{name}"`).
    pub fn adt_symbol(&self, adt_key: &str) -> Option<SymbolId> {
        let (mod_path, name) = adt_key.split_once("::")?;
        for (id, rec) in &self.top_symbols {
            if id.module_path == mod_path
                && matches!(id.kind, SymbolKind::Struct | SymbolKind::Enum)
                && rec.name == name
            {
                return Some(id.clone());
            }
        }
        None
    }

    /// Returns all fields of the ADT identified by `adt_key`.
    pub fn adt_fields(&self, adt_key: &str) -> Vec<AdtMemberInfo> {
        let Some(cat) = self.completion_catalog.adt_members.get(adt_key) else {
            return Vec::new();
        };
        cat.fields
            .iter()
            .filter_map(|r| {
                Some(AdtMemberInfo {
                    name: r.name.clone(),
                    kind: r.kind,
                    symbol: r.symbol.clone()?,
                    ty: r.ty.clone(),
                    adt_key: r.adt_key.clone(),
                    elem_adt_key: r.elem_adt_key.clone(),
                })
            })
            .collect()
    }

    /// Returns all enum variants of the ADT identified by `adt_key`.
    pub fn adt_variants(&self, adt_key: &str) -> Vec<AdtMemberInfo> {
        let Some(cat) = self.completion_catalog.adt_members.get(adt_key) else {
            return Vec::new();
        };
        cat.variants
            .iter()
            .filter_map(|r| {
                Some(AdtMemberInfo {
                    name: r.name.clone(),
                    kind: r.kind,
                    symbol: r.symbol.clone()?,
                    ty: r.ty.clone(),
                    adt_key: r.adt_key.clone(),
                    elem_adt_key: r.elem_adt_key.clone(),
                })
            })
            .collect()
    }

    /// Returns all declared inline, inherent, and trait methods on the ADT `adt_key`.
    pub fn adt_methods(&self, adt_key: &str) -> Vec<AdtMemberInfo> {
        let Some(cat) = self.completion_catalog.adt_members.get(adt_key) else {
            return Vec::new();
        };
        cat.methods
            .iter()
            .chain(&cat.generic_impl_methods)
            .filter_map(|r| {
                Some(AdtMemberInfo {
                    name: r.name.clone(),
                    kind: r.kind,
                    symbol: r.symbol.clone()?,
                    ty: r.ty.clone(),
                    adt_key: r.adt_key.clone(),
                    elem_adt_key: r.elem_adt_key.clone(),
                })
            })
            .collect()
    }

    fn frags_at(&self, file: FileId, byte_offset: usize) -> Vec<&FnSemanticFragment> {
        let Some(frags) = self.fn_fragments_by_file.get(&file) else {
            return Vec::new();
        };
        frags
            .iter()
            .filter(|f| span_contains_inclusive(f.fn_span, byte_offset))
            .map(Arc::as_ref)
            .collect()
    }

    fn lookup_symbol_with_frags<'s>(
        &'s self,
        id: &SymbolId,
        frags: &[&'s FnSemanticFragment],
    ) -> Option<&'s SymbolRecord> {
        if let Some(rec) = self.top_symbols.get(id) {
            return Some(rec);
        }
        for frag in frags {
            if let Some(rec) = frag.local_symbols.get(id) {
                return Some(rec);
            }
        }
        self.symbol_info(id)
    }

    fn best_ref_at<'s>(
        &'s self,
        file: FileId,
        frags: &[&'s FnSemanticFragment],
        byte_offset: usize,
        prefer_non_synthetic: bool,
    ) -> Option<&'s ReferenceEntry> {
        let mut best: Option<&'s ReferenceEntry> = None;
        let mut consider = |r: &'s ReferenceEntry| {
            if prefer_non_synthetic && r.ref_kind == ReferenceKind::Synthetic {
                return;
            }
            if !span_contains_inclusive(r.origin_span, byte_offset) {
                return;
            }
            let len = span_len(r.origin_span);
            let prio = match r.ref_kind {
                ReferenceKind::Normal => 0u8,
                ReferenceKind::ShorthandLocalPun => 1u8,
                ReferenceKind::ShorthandFieldPun => 2u8,
                ReferenceKind::Synthetic => 3u8,
            };
            let replace = best.is_none_or(|b| {
                let blen = span_len(b.origin_span);
                let bprio = match b.ref_kind {
                    ReferenceKind::Normal => 0u8,
                    ReferenceKind::ShorthandLocalPun => 1u8,
                    ReferenceKind::ShorthandFieldPun => 2u8,
                    ReferenceKind::Synthetic => 3u8,
                };
                len < blen || (len == blen && prio < bprio)
            });
            if replace {
                best = Some(r);
            }
        };
        if let Some(top) = self.top_refs_by_file.get(&file) {
            for r in top {
                consider(r);
            }
        }
        for f in frags {
            for r in &f.refs {
                consider(r);
            }
        }
        best
    }

    /// Resolves the definition at `(file, byte_offset)`.
    pub fn definition_at(&self, file: FileId, byte_offset: usize) -> Option<DefinitionResult> {
        let frags = self.frags_at(file, byte_offset);
        if let Some(entry) = self
            .best_ref_at(file, &frags, byte_offset, true)
            .or_else(|| self.best_ref_at(file, &frags, byte_offset, false))
        {
            let target_id = self
                .import_alias_targets
                .get(&entry.target)
                .unwrap_or(&entry.target);
            if let Some(sym) = self.lookup_symbol_with_frags(target_id, &frags) {
                return Some(DefinitionResult {
                    origin_span: entry.origin_span,
                    symbol: sym.id.clone(),
                    target: sym.location.clone(),
                    instantiation: entry.instantiation.clone(),
                });
            }
        }
        if let Some((span, sym_id)) = best_tightest_across(
            self.top_decls_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.decls.as_slice(),
            |(sp, _)| *sp,
            byte_offset,
        ) {
            let target_id = self.import_alias_targets.get(sym_id).unwrap_or(sym_id);
            if let Some(sym) = self.lookup_symbol_with_frags(target_id, &frags) {
                return Some(DefinitionResult {
                    origin_span: *span,
                    symbol: sym.id.clone(),
                    target: sym.location.clone(),
                    instantiation: None,
                });
            }
        }
        None
    }

    /// Resolves the canonical target symbol (and rename equivalence group) at `(file, byte_offset)`.
    pub fn symbol_at(&self, file: FileId, byte_offset: usize) -> Option<ResolvedSymbolTarget> {
        let frags = self.frags_at(file, byte_offset);
        let best_decl = best_tightest_across(
            self.top_decls_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.decls.as_slice(),
            |(sp, _)| *sp,
            byte_offset,
        );
        let best_ref = self.best_ref_at(file, &frags, byte_offset, true);

        let decl_len = best_decl.map(|(sp, _)| span_len(*sp)).unwrap_or(usize::MAX);
        let ref_len = best_ref
            .map(|r| span_len(r.origin_span))
            .unwrap_or(usize::MAX);

        if let Some((sp, sym_id)) = best_decl
            && decl_len <= ref_len
            && let Some(raw_sym) = self.lookup_symbol_with_frags(sym_id, &frags)
        {
            let canon = self.canonical_symbol(&raw_sym.id);
            let record = self
                .lookup_symbol_with_frags(&canon, &frags)
                .unwrap_or(raw_sym)
                .clone();
            let group_symbols = self.equivalent_symbols(&canon);
            return Some(ResolvedSymbolTarget {
                origin_span: *sp,
                canonical_symbol: canon,
                record,
                group_symbols,
                is_declaration: true,
                ref_kind: ReferenceKind::Normal,
            });
        }

        if let Some(r) = best_ref
            && let Some(raw_sym) = self.lookup_symbol_with_frags(&r.target, &frags)
        {
            let canon = self.canonical_symbol(&raw_sym.id);
            let record = self
                .lookup_symbol_with_frags(&canon, &frags)
                .unwrap_or(raw_sym)
                .clone();
            let group_symbols = self.equivalent_symbols(&canon);
            return Some(ResolvedSymbolTarget {
                origin_span: r.origin_span,
                canonical_symbol: canon,
                record,
                group_symbols,
                is_declaration: false,
                ref_kind: r.ref_kind,
            });
        }

        None
    }

    /// Collects all semantic occurrences (optionally including declarations) of `canonical`
    /// and its trait-impl equivalence group across all indexed files.
    pub fn references_for(
        &self,
        canonical: &SymbolId,
        include_declaration: bool,
    ) -> Vec<SemanticReference> {
        let group: HashSet<SymbolId> = self.equivalent_symbols(canonical).into_iter().collect();
        let mut out = Vec::new();
        let mut seen: HashSet<(FileId, usize, usize, ReferenceKind)> = HashSet::new();

        let mut push_occ =
            |span: Span, symbol: &SymbolId, is_decl: bool, ref_kind: ReferenceKind| {
                if is_empty_span(span) || ref_kind == ReferenceKind::Synthetic {
                    return;
                }
                if seen.insert((span.file, span.start, span.end, ref_kind)) {
                    out.push(SemanticReference {
                        file: span.file,
                        span,
                        symbol: symbol.clone(),
                        is_declaration: is_decl,
                        ref_kind,
                    });
                }
            };

        if include_declaration {
            for decls in self.top_decls_by_file.values() {
                for (sp, sym_id) in decls {
                    if group.contains(sym_id) {
                        push_occ(*sp, sym_id, true, ReferenceKind::Normal);
                    }
                }
            }
            for frag in self.fn_fragments.values() {
                for (sp, sym_id) in &frag.decls {
                    if group.contains(sym_id) {
                        push_occ(*sp, sym_id, true, ReferenceKind::Normal);
                    }
                }
            }
        }

        for refs in self.top_refs_by_file.values() {
            for r in refs {
                if group.contains(&r.target) {
                    push_occ(r.origin_span, &r.target, false, r.ref_kind);
                }
            }
        }
        for frag in self.fn_fragments.values() {
            for r in &frag.refs {
                if group.contains(&r.target) {
                    push_occ(r.origin_span, &r.target, false, r.ref_kind);
                }
            }
        }

        // If a declaration span also appeared as a reference (e.g., ref-binding pattern),
        // keep the declaration record if `include_declaration`, or drop it if not.
        if !include_declaration {
            let decl_spans: HashSet<(FileId, usize, usize)> = self
                .top_decls_by_file
                .values()
                .flatten()
                .chain(self.fn_fragments.values().flat_map(|f| f.decls.iter()))
                .filter(|(_, sym_id)| group.contains(sym_id))
                .map(|(sp, _)| (sp.file, sp.start, sp.end))
                .collect();
            out.retain(|occ| !decl_spans.contains(&(occ.file, occ.span.start, occ.span.end)));
        }

        out.sort_by_key(|o| {
            (
                o.file.0,
                o.span.start,
                o.span.end,
                !o.is_declaration,
                o.ref_kind,
            )
        });
        out
    }

    /// Resolves the target symbol at `(file, byte_offset)` and returns all its semantic references.
    pub fn references_at(
        &self,
        file: FileId,
        byte_offset: usize,
        include_declaration: bool,
    ) -> Option<(ResolvedSymbolTarget, Vec<SemanticReference>)> {
        let target = self.symbol_at(file, byte_offset)?;
        let refs = self.references_for(&target.canonical_symbol, include_declaration);
        Some((target, refs))
    }

    /// Queries the inferred type, callable signature, and generic instantiation
    /// at `(file, byte_offset)`.
    pub fn type_at(&self, file: FileId, byte_offset: usize) -> Option<TypeQueryResult> {
        let frags = self.frags_at(file, byte_offset);
        let best_ref = best_tightest_across(
            self.top_refs_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.refs.as_slice(),
            |r| r.origin_span,
            byte_offset,
        );
        let best_decl = best_tightest_across(
            self.top_decls_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.decls.as_slice(),
            |(sp, _)| *sp,
            byte_offset,
        );
        let best_expr = best_tightest_across(
            None,
            &frags,
            |f| f.types.as_slice(),
            |e| e.span,
            byte_offset,
        );

        // Prefer the tightest span; on equal span length prefer reference > decl > expr.
        let mut chosen: Option<(usize, u8, TypeQueryResult)> = None;
        if let Some(r) = best_ref {
            let len = span_len(r.origin_span);
            chosen = Some((
                len,
                0,
                TypeQueryResult {
                    span: r.origin_span,
                    ty: r.ty.clone(),
                    signature: r.signature.clone(),
                    instantiation: r.instantiation.clone(),
                    is_error: r.is_error,
                },
            ));
        }
        if let Some((sp, sym_id)) = best_decl
            && let Some(sym) = self.lookup_symbol_with_frags(sym_id, &frags)
        {
            let len = span_len(*sp);
            let replace = chosen.as_ref().is_none_or(|(best_len, best_prio, _)| {
                len < *best_len || (len == *best_len && 1 < *best_prio)
            });
            if replace {
                let sig = matches!(
                    sym.id.kind,
                    SymbolKind::Function | SymbolKind::Method | SymbolKind::ForeignFunction
                )
                .then(|| sym.label.clone());
                chosen = Some((
                    len,
                    1,
                    TypeQueryResult {
                        span: *sp,
                        ty: sym.ty.clone(),
                        signature: sig,
                        instantiation: None,
                        is_error: sym.ty.contains("<error>"),
                    },
                ));
            }
        }
        if let Some(e) = best_expr {
            let len = span_len(e.span);
            let replace = chosen.as_ref().is_none_or(|(best_len, best_prio, _)| {
                len < *best_len || (len == *best_len && 2 < *best_prio)
            });
            if replace {
                chosen = Some((
                    len,
                    2,
                    TypeQueryResult {
                        span: e.span,
                        ty: e.ty.clone(),
                        signature: e.signature.clone(),
                        instantiation: e.instantiation.clone(),
                        is_error: e.is_error,
                    },
                ));
            }
        }
        chosen.map(|(_, _, res)| res)
    }

    /// Queries rich hover information at `(file, byte_offset)`.
    pub fn hover_at(&self, file: FileId, byte_offset: usize) -> Option<HoverResult> {
        let frags = self.frags_at(file, byte_offset);
        let best_ref = best_tightest_across(
            self.top_refs_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.refs.as_slice(),
            |r| r.origin_span,
            byte_offset,
        );
        let best_decl = best_tightest_across(
            self.top_decls_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.decls.as_slice(),
            |(sp, _)| *sp,
            byte_offset,
        );
        let best_expr = best_tightest_across(
            None,
            &frags,
            |f| f.types.as_slice(),
            |e| e.span,
            byte_offset,
        );

        // Pick tightest span across references, declarations, and typed expressions.
        let ref_len = best_ref
            .map(|r| span_len(r.origin_span))
            .unwrap_or(usize::MAX);
        let decl_len = best_decl.map(|(sp, _)| span_len(*sp)).unwrap_or(usize::MAX);
        let expr_len = best_expr.map(|e| span_len(e.span)).unwrap_or(usize::MAX);

        if let Some(r) = best_ref
            && ref_len <= decl_len
            && ref_len <= expr_len
            && let Some(sym) = self.lookup_symbol_with_frags(&r.target, &frags)
        {
            let label = r.signature.clone().unwrap_or_else(|| sym.label.clone());
            return Some(HoverResult {
                span: r.origin_span,
                symbol: Some(sym.id.clone()),
                label,
                ty: r.ty.clone(),
                instantiation: r.instantiation.clone(),
                definition: Some(sym.location.clone()),
                container: sym.container.clone(),
            });
        }

        if let Some((sp, sym_id)) = best_decl
            && decl_len <= expr_len
            && let Some(sym) = self.lookup_symbol_with_frags(sym_id, &frags)
        {
            return Some(HoverResult {
                span: *sp,
                symbol: Some(sym.id.clone()),
                label: sym.label.clone(),
                ty: sym.ty.clone(),
                instantiation: None,
                definition: Some(sym.location.clone()),
                container: sym.container.clone(),
            });
        }

        if let Some(e) = best_expr {
            let label = e.signature.clone().unwrap_or_else(|| e.ty.clone());
            return Some(HoverResult {
                span: e.span,
                symbol: None,
                label,
                ty: e.ty.clone(),
                instantiation: e.instantiation.clone(),
                definition: None,
                container: None,
            });
        }

        None
    }
}

/// Builds an opt-in [`SemanticIndex`] for `modules`, tolerating local type
/// errors while honoring `cancel`.
pub fn build_semantic_index(
    modules: &[SemanticModuleInput<'_>],
    limits: Limits,
    cancel: Option<&CancellationToken>,
) -> Result<SemanticIndex, Vec<Diagnostic>> {
    build_semantic_index_incremental(modules, limits, None, cancel)
}

/// Incremental variant of [`build_semantic_index`] that reuses unchanged
/// per-function [`FnSemanticFragment`]s from `prev_index` whenever module-level
/// declarations and function signatures are unchanged (E7.6), while enforcing
/// exact reachable function-instance budget semantics (`limits.instances`, E7.7/E7.10).
pub fn build_semantic_index_incremental(
    modules: &[SemanticModuleInput<'_>],
    limits: Limits,
    prev_index: Option<&SemanticIndex>,
    cancel: Option<&CancellationToken>,
) -> Result<SemanticIndex, Vec<Diagnostic>> {
    let candidates: [&SemanticIndex; 1];
    let slice: &[&SemanticIndex] = match prev_index {
        Some(p) => {
            candidates = [p];
            &candidates
        }
        None => &[],
    };
    build_semantic_index_with_prev_candidates(modules, limits, slice, cancel)
}

/// Multi-candidate variant of [`build_semantic_index_incremental`] that searches
/// `prev_candidates` (ordered from most recent to oldest) for the first candidate
/// whose `program_sigs_fp` matches the current program's full declaration and
/// signature fingerprint, preventing cross-version semantic mismatch while still
/// reusing unchanged fragments when reverting signatures across edits (E7.9/E7.10).
pub fn build_semantic_index_with_prev_candidates(
    modules: &[SemanticModuleInput<'_>],
    limits: Limits,
    prev_candidates: &[&SemanticIndex],
    cancel: Option<&CancellationToken>,
) -> Result<SemanticIndex, Vec<Diagnostic>> {
    check_cancel(cancel)?;
    if modules.is_empty() {
        return Ok(SemanticIndex {
            is_type_clean: true,
            ..SemanticIndex::default()
        });
    }

    let any_formal = modules.iter().any(|m| m.ast.has_formal_or_ghost);
    let owned_stripped: Vec<Option<ast::Module>>;
    let module_inputs: Vec<ModuleInput<'_>> = if any_formal {
        owned_stripped = modules
            .iter()
            .map(|m| {
                m.ast
                    .has_formal_or_ghost
                    .then(|| zil_syntax::strip_formal_and_ghost(m.ast))
            })
            .collect();
        modules
            .iter()
            .zip(&owned_stripped)
            .map(|(m, stripped)| ModuleInput {
                path: m.path.clone(),
                ast: stripped.as_ref().unwrap_or(m.ast),
            })
            .collect()
    } else {
        owned_stripped = Vec::new();
        modules
            .iter()
            .map(|m| ModuleInput {
                path: m.path.clone(),
                ast: m.ast,
            })
            .collect()
    };

    let sem_modules: Vec<SemanticModuleInput<'_>> = if any_formal {
        modules
            .iter()
            .zip(owned_stripped.iter())
            .map(|(m, stripped)| SemanticModuleInput {
                path: m.path.clone(),
                file_id: m.file_id,
                text: m.text,
                ast: stripped.as_ref().unwrap_or(m.ast),
                name_spans: m.name_spans,
            })
            .collect()
    } else {
        modules
            .iter()
            .map(|m| SemanticModuleInput {
                path: m.path.clone(),
                file_id: m.file_id,
                text: m.text,
                ast: m.ast,
                name_spans: m.name_spans,
            })
            .collect()
    };

    let mut types = Types::default();
    let mut diags = Vec::new();
    let collected = items::collect_program(&module_inputs, &mut types, &mut diags);
    check_cancel(cancel)?;

    let is_ct_flags: Vec<bool> = collected
        .fns
        .iter()
        .map(|f| {
            matches!(types.data(f.result), TyData::Type)
                || f.params
                    .iter()
                    .any(|p| matches!(types.data(p.ty), TyData::Type))
        })
        .collect();

    let program_sigs_fp = compute_program_sigs_fp(&sem_modules, &collected, &is_ct_flags);
    let item_table_fp = compute_item_table_fp(&collected);
    let fn_keys = compute_unique_fn_keys(&collected);
    let attrs_by_span = collect_fn_attrs_by_span(&sem_modules, collected.fns.len());
    let fn_text_fps = compute_fn_text_fps(&sem_modules, &collected, &attrs_by_span);

    // Only reuse cached fragments when item collection succeeded cleanly and the
    // candidate's full module/signature fingerprint matches the current program.
    // Reachable instance dependencies are preserved directly on each fragment
    // (with on-demand restore fallback if missing), so no budget-size heuristic is needed.
    let matched_prev = if diags.is_empty() {
        prev_candidates
            .iter()
            .copied()
            .find(|p| p.program_sigs_fp == program_sigs_fp)
    } else {
        None
    };

    let mut reused_frags: Vec<Option<Arc<FnSemanticFragment>>> = vec![None; collected.fns.len()];
    if let Some(prev) = matched_prev {
        for (i, fdecl) in collected.fns.iter().enumerate() {
            if is_ct_flags[i] {
                continue;
            }
            if let Some(key) = &fn_keys[i]
                && let Some(pf) = prev.fn_fragments.get(key)
                && !pf.had_error
                && pf.fn_text_fp == fn_text_fps[i]
            {
                let span = fdecl.ast.span;
                let frag = if pf.file_id == span.file && pf.fn_span.start == span.start {
                    Arc::clone(pf)
                } else {
                    Arc::new(pf.shifted(span.file, span))
                };
                reused_frags[i] = Some(frag);
            }
        }
    }
    let fn_ast_fps = compute_fn_ast_fps_lazy(&collected, &attrs_by_span, &reused_frags);

    let mut thir_fns: Vec<Option<Rc<ThirFn>>> = vec![None; collected.fns.len()];
    let mut fn_receivers: Vec<HashMap<Span, Ty>> = vec![HashMap::new(); collected.fns.len()];
    let mut fn_had_error: Vec<bool> = vec![false; collected.fns.len()];
    let mut tolerant_inferred_fns = 0usize;
    let mut empty_ct: [Option<Rc<ThirFn>>; 0] = [];
    for (i, &is_ct) in is_ct_flags.iter().enumerate() {
        if is_ct {
            check_cancel(cancel)?;
            let before = diags.len();
            tolerant_inferred_fns += 1;
            let (thir, receivers) = infer::infer_fn_tolerant_with_receivers(
                &collected,
                &mut types,
                &mut diags,
                &mut empty_ct,
                None,
                limits,
                FnRef(i as u32),
            );
            thir_fns[i] = thir.map(Rc::new);
            fn_receivers[i] = receivers;
            fn_had_error[i] = diags.len() > before;
        }
    }
    for (i, &is_ct) in is_ct_flags.iter().enumerate() {
        if !is_ct && reused_frags[i].is_none() {
            check_cancel(cancel)?;
            let before = diags.len();
            tolerant_inferred_fns += 1;
            let (thir, receivers) = infer::infer_fn_tolerant_with_receivers(
                &collected,
                &mut types,
                &mut diags,
                &mut thir_fns,
                None,
                limits,
                FnRef(i as u32),
            );
            thir_fns[i] = thir.map(Rc::new);
            fn_receivers[i] = receivers;
            fn_had_error[i] = diags.len() > before;
        }
    }
    check_cancel(cancel)?;

    let mut fresh_budget_edges: Vec<Option<(Arc<[BudgetEdge]>, bool)>> =
        vec![None; collected.fns.len()];
    for (i, thir_opt) in thir_fns.iter().enumerate() {
        if let Some(thir) = thir_opt.as_deref() {
            let (edges, complete) = extract_budget_edges(
                &collected,
                &types,
                thir,
                collected.fns[i].ast.span,
                fn_had_error[i],
            );
            fresh_budget_edges[i] = Some((edges, complete));
        }
    }

    // Exact reachable monomorphic function-instance budget enforcement (E7.7 / E7.10),
    // matching `build::Mono` across non-generic roots, generic instantiations,
    // concrete trait impl dispatch, dyn vtable slots, and closure function instances.
    // Reused fragments supply their recorded `instance_deps` directly when `item_table_fp`
    // matches; any reachable function lacking complete edges is restored on-demand.
    check_instance_budget(
        &collected,
        &mut types,
        &mut diags,
        &mut thir_fns,
        &mut fn_had_error,
        &mut reused_frags,
        &mut fresh_budget_edges,
        &mut tolerant_inferred_fns,
        &is_ct_flags,
        item_table_fp,
        limits,
        cancel,
    )?;

    let mut builder = IndexBuilder::new(
        &sem_modules,
        &collected,
        &mut types,
        &thir_fns,
        &fn_receivers,
        program_sigs_fp,
        item_table_fp,
        fn_keys,
        fn_ast_fps,
        fn_text_fps,
        fn_had_error,
        reused_frags,
        fresh_budget_edges,
    );
    builder.collect_all_declarations(cancel)?;
    builder.collect_top_references(cancel)?;
    builder.populate_completion_catalog();
    builder.collect_fn_fragments(cancel)?;

    let mut index = builder.finish();
    index.tolerant_inferred_fns = tolerant_inferred_fns;
    index.is_type_clean = diags.is_empty();
    index.diagnostics = diags;
    Ok(index)
}

/// Builds or incrementally updates a [`SemanticIndex`] directly from already-collected
/// [`Items`], [`Types`], and freshly inferred [`ThirFn`]s without repeating item
/// collection or type inference (E7.4 / E7.6 / E7.9).
///
/// `prev_index` MUST belong to the exact same verified compilation baseline used to
/// compute `reused_roots` (never an unrelated quick-query or partial-error snapshot).
/// For any function whose `thir_fns[i]` is `None`:
/// - Reuses its [`FnSemanticFragment`] from `prev_index` in O(1) when its semantic
///   validity is proven (`is_reused_root` against the bound baseline, OR `sigs_match`),
///   `!pf.had_error`, and `pf.fn_text_fp == fn_text_fps[i]`.
/// - If `prev_index` is present yet an isolated function lacks a provably valid
///   fragment (for example, a comment edit inside a reused root, an uninstantiated
///   generic across a signature change, or a dirty function with a local type error),
///   on-demand infers only that function rather than discarding all other valid fragments.
/// - If `prev_index` is absent and `reused_roots` skipped root functions (e.g. a
///   baseline originally populated by ordinary CLI `check` without name spans),
///   returns `Ok(None)` fail-closed so `diagnose` pays zero extra inference cost.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_semantic_index_from_parts<'a>(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'a>,
    types: &mut Types,
    thir_fns: &[Option<Rc<ThirFn>>],
    reused_roots: Option<&[bool]>,
    prev_index: Option<&SemanticIndex>,
    limits: Limits,
    cancel: Option<&CancellationToken>,
    validate_budget: bool,
    precomputed_sigs_fp: Option<Fingerprint>,
) -> Result<Option<(SemanticIndex, usize)>, Vec<Diagnostic>> {
    build_semantic_index_from_parts_inner(
        modules,
        items,
        types,
        thir_fns,
        reused_roots,
        prev_index,
        None,
        limits,
        cancel,
        validate_budget,
        precomputed_sigs_fp,
    )
}

/// Partial-error variant of [`build_semantic_index_from_parts`] used when incremental
/// `diagnose` hits a proven-exact dirty-function type error: reuses all unchanged
/// fragments from `prev_index`, runs tolerant inference ONLY on the errored dirty
/// function(s), validates reachable instance budgets, and returns a `PartialWithErrors`
/// [`SemanticIndex`] so post-error IDE hover/definition/completion need zero rebuilds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_partial_semantic_index_from_parts<'a>(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'a>,
    types: &mut Types,
    thir_fns: &[Option<Rc<ThirFn>>],
    reused_roots: Option<&[bool]>,
    prev_index: Option<&SemanticIndex>,
    partial_diags: &[Diagnostic],
    limits: Limits,
    cancel: Option<&CancellationToken>,
    precomputed_sigs_fp: Option<Fingerprint>,
) -> Result<Option<(SemanticIndex, usize)>, Vec<Diagnostic>> {
    build_semantic_index_from_parts_inner(
        modules,
        items,
        types,
        thir_fns,
        reused_roots,
        prev_index,
        Some(partial_diags),
        limits,
        cancel,
        true,
        precomputed_sigs_fp,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_semantic_index_from_parts_inner<'a>(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'a>,
    types: &mut Types,
    thir_fns: &[Option<Rc<ThirFn>>],
    reused_roots: Option<&[bool]>,
    prev_index: Option<&SemanticIndex>,
    partial_diags: Option<&[Diagnostic]>,
    limits: Limits,
    cancel: Option<&CancellationToken>,
    validate_budget: bool,
    precomputed_sigs_fp: Option<Fingerprint>,
) -> Result<Option<(SemanticIndex, usize)>, Vec<Diagnostic>> {
    check_cancel(cancel)?;
    let is_ct_flags: Vec<bool> = items
        .fns
        .iter()
        .map(|f| {
            matches!(types.data(f.result), TyData::Type)
                || f.params
                    .iter()
                    .any(|p| matches!(types.data(p.ty), TyData::Type))
        })
        .collect();
    let program_sigs_fp = precomputed_sigs_fp
        .unwrap_or_else(|| compute_program_sigs_fp(modules, items, &is_ct_flags));
    let item_table_fp = compute_item_table_fp(items);
    let fn_keys = compute_unique_fn_keys(items);
    let attrs_by_span = collect_fn_attrs_by_span(modules, items.fns.len());
    let fn_text_fps = compute_fn_text_fps(modules, items, &attrs_by_span);
    let sigs_match = prev_index.is_some_and(|p| p.program_sigs_fp == program_sigs_fp);

    let mut reused_frags: Vec<Option<Arc<FnSemanticFragment>>> = vec![None; items.fns.len()];
    let mut repair_indices: Vec<usize> = Vec::new();
    for (i, fdecl) in items.fns.iter().enumerate() {
        let has_thir = thir_fns.get(i).and_then(|o| o.as_ref()).is_some();
        let is_reused_root = reused_roots
            .and_then(|r| r.get(i).copied())
            .unwrap_or(false);
        if let Some(prev) = prev_index {
            let can_reuse = (!has_thir && is_reused_root) || (!is_ct_flags[i] && sigs_match);
            if can_reuse
                && let Some(pf) = fn_keys[i]
                    .as_deref()
                    .and_then(|key| prev.fn_fragments.get(key))
                    .filter(|pf| !pf.had_error && pf.fn_text_fp == fn_text_fps[i])
            {
                let span = fdecl.ast.span;
                let frag = if pf.file_id == span.file && pf.fn_span.start == span.start {
                    Arc::clone(pf)
                } else {
                    Arc::new(pf.shifted(span.file, span))
                };
                reused_frags[i] = Some(frag);
                continue;
            }
        }
        if has_thir {
            continue;
        }
        if prev_index.is_none() && is_reused_root {
            return Ok(None);
        }
        repair_indices.push(i);
    }
    let fn_ast_fps = compute_fn_ast_fps_lazy(items, &attrs_by_span, &reused_frags);

    let mut owned_thir: Vec<Option<Rc<ThirFn>>> = if repair_indices.is_empty() && !validate_budget {
        Vec::new()
    } else {
        thir_fns.to_vec()
    };
    let mut fn_receivers: Vec<HashMap<Span, Ty>> = vec![HashMap::new(); items.fns.len()];
    let mut fn_had_error = vec![false; items.fns.len()];
    let mut extra_inferred = 0usize;
    let mut repair_diags = Vec::new();
    if !repair_indices.is_empty() {
        for idx in repair_indices {
            check_cancel(cancel)?;
            let before = repair_diags.len();
            extra_inferred += 1;
            let (thir, receivers) = infer::infer_fn_tolerant_with_receivers(
                items,
                types,
                &mut repair_diags,
                &mut owned_thir,
                None,
                limits,
                FnRef(idx as u32),
            );
            owned_thir[idx] = thir.map(Rc::new);
            fn_receivers[idx] = receivers;
            fn_had_error[idx] = repair_diags.len() > before;
        }
    }

    let mut fresh_budget_edges: Vec<Option<(Arc<[BudgetEdge]>, bool)>> = {
        let slice = if owned_thir.is_empty() {
            thir_fns
        } else {
            &owned_thir
        };
        slice
            .iter()
            .enumerate()
            .map(|(i, thir_opt)| {
                if reused_frags[i].is_some() {
                    return None;
                }
                thir_opt.as_deref().map(|thir| {
                    extract_budget_edges(items, types, thir, items.fns[i].ast.span, fn_had_error[i])
                })
            })
            .collect()
    };

    if validate_budget {
        // Validate reachable instance budgets fail-closed before publishing any
        // early pre-Mono or partial snapshot so ResourceLimit/Cancel never leaks.
        let mut budget_diags = Vec::new();
        if check_instance_budget(
            items,
            types,
            &mut budget_diags,
            &mut owned_thir,
            &mut fn_had_error,
            &mut reused_frags,
            &mut fresh_budget_edges,
            &mut extra_inferred,
            &is_ct_flags,
            item_table_fp,
            limits,
            cancel,
        )
        .is_err()
        {
            check_cancel(cancel)?;
            return Ok(None);
        }
    }

    let effective_thir: &[Option<Rc<ThirFn>>] = if owned_thir.is_empty() {
        thir_fns
    } else {
        &owned_thir
    };

    let mut builder = IndexBuilder::new(
        modules,
        items,
        types,
        effective_thir,
        &fn_receivers,
        program_sigs_fp,
        item_table_fp,
        fn_keys,
        fn_ast_fps,
        fn_text_fps,
        fn_had_error,
        reused_frags,
        fresh_budget_edges,
    );
    builder.collect_all_declarations(cancel)?;
    builder.collect_top_references(cancel)?;
    builder.populate_completion_catalog();
    builder.collect_fn_fragments(cancel)?;
    let mut index = builder.finish();
    index.tolerant_inferred_fns = extra_inferred;
    if let Some(pdiags) = partial_diags {
        index.is_type_clean = false;
        index.diagnostics = pdiags.to_vec();
    } else {
        index.is_type_clean = true;
    }
    Ok(Some((index, extra_inferred)))
}

fn check_cancel(cancel: Option<&CancellationToken>) -> Result<(), Vec<Diagnostic>> {
    if let Some(tok) = cancel {
        tok.check(Phase::Types).map_err(|d| vec![d])
    } else {
        Ok(())
    }
}

fn export_scope_addr(types: &Types, spec: ScopeAddrSpec) -> BudgetScopeAddrSpec {
    match types.shallow_scope_addr(spec) {
        ScopeAddrSpec::Concrete(a) => BudgetScopeAddrSpec::Concrete(a),
        ScopeAddrSpec::Param(p) => BudgetScopeAddrSpec::Param(p),
        ScopeAddrSpec::Var(_) => BudgetScopeAddrSpec::Concrete(ScopeAddr::Native),
    }
}

fn import_scope_addr(spec: BudgetScopeAddrSpec) -> ScopeAddrSpec {
    match spec {
        BudgetScopeAddrSpec::Concrete(a) => ScopeAddrSpec::Concrete(a),
        BudgetScopeAddrSpec::Param(p) => ScopeAddrSpec::Param(p),
    }
}

fn export_budget_ty(types: &Types, ty: Ty, depth: usize) -> Option<BudgetTy> {
    if depth > 32 {
        return None;
    }
    let r = types.shallow(ty);
    let d = depth + 1;
    let export_vec = |xs: &[Ty]| -> Option<Vec<BudgetTy>> {
        xs.iter().map(|&t| export_budget_ty(types, t, d)).collect()
    };
    Some(match types.data(r).clone() {
        TyData::Unit => BudgetTy::Unit,
        TyData::Bool => BudgetTy::Bool,
        TyData::Never => BudgetTy::Never,
        TyData::Int(i) => BudgetTy::Int(i),
        TyData::Float(f) => BudgetTy::Float(f),
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => BudgetTy::Adt {
            adt,
            args: export_vec(&args)?,
            regions,
            scope_addrs: scope_addrs
                .into_iter()
                .map(|s| export_scope_addr(types, s))
                .collect(),
        },
        TyData::Tuple(elems) => BudgetTy::Tuple(export_vec(&elems)?),
        TyData::Union { members, dedup } => BudgetTy::Union {
            members: export_vec(&members)?,
            dedup,
        },
        TyData::Array { element, length } => BudgetTy::Array {
            element: Box::new(export_budget_ty(types, element, d)?),
            length,
        },
        TyData::Slice(element) => BudgetTy::Slice(Box::new(export_budget_ty(types, element, d)?)),
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => BudgetTy::Ref {
            region,
            mutable,
            pointee: Box::new(export_budget_ty(types, pointee, d)?),
        },
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => BudgetTy::ScopePtr {
            scope,
            addr: export_scope_addr(types, addr),
            pointee: Box::new(export_budget_ty(types, pointee, d)?),
        },
        TyData::RawPtr { write, pointee } => BudgetTy::RawPtr {
            write,
            pointee: Box::new(export_budget_ty(types, pointee, d)?),
        },
        TyData::Opaque(ok) => BudgetTy::Opaque(match ok {
            OpaqueKind::Mutex(t) => {
                BudgetOpaqueKind::Mutex(Box::new(export_budget_ty(types, t, d)?))
            }
            OpaqueKind::MutexGuard(t) => {
                BudgetOpaqueKind::MutexGuard(Box::new(export_budget_ty(types, t, d)?))
            }
            OpaqueKind::ForeignHandle => BudgetOpaqueKind::ForeignHandle,
            OpaqueKind::CVoid => BudgetOpaqueKind::CVoid,
            OpaqueKind::ForeignCallback { params, result } => BudgetOpaqueKind::ForeignCallback {
                params: export_vec(&params)?,
                result: Box::new(export_budget_ty(types, result, d)?),
            },
            OpaqueKind::SyncCell(k) => BudgetOpaqueKind::SyncCell(k),
            OpaqueKind::ScopeArena(a) => BudgetOpaqueKind::ScopeArena(export_scope_addr(types, a)),
            OpaqueKind::Pool(t) => BudgetOpaqueKind::Pool(Box::new(export_budget_ty(types, t, d)?)),
            OpaqueKind::PoolKey(k) => BudgetOpaqueKind::PoolKey(k),
            OpaqueKind::Cell(t) => BudgetOpaqueKind::Cell(Box::new(export_budget_ty(types, t, d)?)),
            OpaqueKind::Vec(t) => BudgetOpaqueKind::Vec(Box::new(export_budget_ty(types, t, d)?)),
            OpaqueKind::VecIntoIter(t) => {
                BudgetOpaqueKind::VecIntoIter(Box::new(export_budget_ty(types, t, d)?))
            }
            OpaqueKind::AsyncTaskScope(r) => BudgetOpaqueKind::AsyncTaskScope(r),
            OpaqueKind::AsyncTask { region, result } => BudgetOpaqueKind::AsyncTask {
                region,
                result: Box::new(export_budget_ty(types, result, d)?),
            },
            OpaqueKind::AsyncTaskGroup => BudgetOpaqueKind::AsyncTaskGroup,
            OpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            } => BudgetOpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args: export_vec(&type_args)?,
                params: export_vec(&params)?,
                result: Box::new(export_budget_ty(types, result, d)?),
            },
        }),
        TyData::ErrorUnion { ok, err } => BudgetTy::ErrorUnion {
            ok: Box::new(export_budget_ty(types, ok, d)?),
            err: Box::new(export_budget_ty(types, err, d)?),
        },
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => BudgetTy::FnPtr {
            params: export_vec(&params)?,
            result: Box::new(export_budget_ty(types, result, d)?),
            requires_trust,
            sync_only,
        },
        TyData::Closure {
            owner,
            id,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params,
            result,
        } => BudgetTy::Closure {
            owner,
            id,
            owner_args: export_vec(&owner_args)?,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params: export_vec(&params)?,
            result: Box::new(export_budget_ty(types, result, d)?),
        },
        TyData::ImplCallable {
            owner,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params,
            result,
        } => BudgetTy::ImplCallable {
            owner,
            owner_args: export_vec(&owner_args)?,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params: export_vec(&params)?,
            result: Box::new(export_budget_ty(types, result, d)?),
        },
        TyData::OpaqueReturn { owner, owner_args } => BudgetTy::OpaqueReturn {
            owner,
            owner_args: export_vec(&owner_args)?,
        },
        TyData::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => BudgetTy::Dyn {
            trait_ref,
            trait_args: export_vec(&trait_args)?,
            trait_regions,
            assoc_bindings: assoc_bindings
                .into_iter()
                .map(|(n, t)| export_budget_ty(types, t, d).map(|bt| (n, bt)))
                .collect::<Option<Vec<_>>>()?,
        },
        TyData::DynCallable {
            kind,
            params,
            result,
        } => BudgetTy::DynCallable {
            kind,
            params: export_vec(&params)?,
            result: Box::new(export_budget_ty(types, result, d)?),
        },
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => BudgetTy::BoxDyn {
            trait_ref,
            trait_args: export_vec(&trait_args)?,
            trait_regions,
            assoc_bindings: assoc_bindings
                .into_iter()
                .map(|(n, t)| export_budget_ty(types, t, d).map(|bt| (n, bt)))
                .collect::<Option<Vec<_>>>()?,
            context: match context {
                Some(c) => Some(Box::new(export_budget_ty(types, c, d)?)),
                None => None,
            },
        },
        TyData::Param(p) => BudgetTy::Param(p),
        TyData::SelfParam => BudgetTy::SelfParam,
        TyData::Assoc {
            base,
            trait_ref,
            name,
        } => BudgetTy::Assoc {
            base: Box::new(export_budget_ty(types, base, d)?),
            trait_ref,
            name,
        },
        TyData::ArrayConst { element, length } => BudgetTy::ArrayConst {
            element: Box::new(export_budget_ty(types, element, d)?),
            length: Box::new(export_budget_ty(types, length, d)?),
        },
        TyData::ConstParam(p) => BudgetTy::ConstParam(p),
        TyData::ConstU32(n) => BudgetTy::ConstU32(n),
        TyData::Type => BudgetTy::Type,
        TyData::Var(_) | TyData::Error => return None,
    })
}

fn import_budget_ty(types: &mut Types, bty: &BudgetTy) -> Ty {
    let data = match bty {
        BudgetTy::Unit => TyData::Unit,
        BudgetTy::Bool => TyData::Bool,
        BudgetTy::Never => TyData::Never,
        BudgetTy::Int(i) => TyData::Int(*i),
        BudgetTy::Float(f) => TyData::Float(*f),
        BudgetTy::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => TyData::Adt {
            adt: *adt,
            args: args.iter().map(|a| import_budget_ty(types, a)).collect(),
            regions: regions.clone(),
            scope_addrs: scope_addrs.iter().map(|&s| import_scope_addr(s)).collect(),
        },
        BudgetTy::Tuple(elems) => {
            TyData::Tuple(elems.iter().map(|e| import_budget_ty(types, e)).collect())
        }
        BudgetTy::Union { members, dedup } => TyData::Union {
            members: members.iter().map(|m| import_budget_ty(types, m)).collect(),
            dedup: *dedup,
        },
        BudgetTy::Array { element, length } => TyData::Array {
            element: import_budget_ty(types, element),
            length: *length,
        },
        BudgetTy::Slice(element) => TyData::Slice(import_budget_ty(types, element)),
        BudgetTy::Ref {
            region,
            mutable,
            pointee,
        } => TyData::Ref {
            region: *region,
            mutable: *mutable,
            pointee: import_budget_ty(types, pointee),
        },
        BudgetTy::ScopePtr {
            scope,
            addr,
            pointee,
        } => TyData::ScopePtr {
            scope: *scope,
            addr: import_scope_addr(*addr),
            pointee: import_budget_ty(types, pointee),
        },
        BudgetTy::RawPtr { write, pointee } => TyData::RawPtr {
            write: *write,
            pointee: import_budget_ty(types, pointee),
        },
        BudgetTy::Opaque(ok) => TyData::Opaque(match ok {
            BudgetOpaqueKind::Mutex(t) => OpaqueKind::Mutex(import_budget_ty(types, t)),
            BudgetOpaqueKind::MutexGuard(t) => OpaqueKind::MutexGuard(import_budget_ty(types, t)),
            BudgetOpaqueKind::ForeignHandle => OpaqueKind::ForeignHandle,
            BudgetOpaqueKind::CVoid => OpaqueKind::CVoid,
            BudgetOpaqueKind::ForeignCallback { params, result } => OpaqueKind::ForeignCallback {
                params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
                result: import_budget_ty(types, result),
            },
            BudgetOpaqueKind::SyncCell(k) => OpaqueKind::SyncCell(*k),
            BudgetOpaqueKind::ScopeArena(a) => OpaqueKind::ScopeArena(import_scope_addr(*a)),
            BudgetOpaqueKind::Pool(t) => OpaqueKind::Pool(import_budget_ty(types, t)),
            BudgetOpaqueKind::PoolKey(k) => OpaqueKind::PoolKey(*k),
            BudgetOpaqueKind::Cell(t) => OpaqueKind::Cell(import_budget_ty(types, t)),
            BudgetOpaqueKind::Vec(t) => OpaqueKind::Vec(import_budget_ty(types, t)),
            BudgetOpaqueKind::VecIntoIter(t) => OpaqueKind::VecIntoIter(import_budget_ty(types, t)),
            BudgetOpaqueKind::AsyncTaskScope(r) => OpaqueKind::AsyncTaskScope(*r),
            BudgetOpaqueKind::AsyncTask { region, result } => OpaqueKind::AsyncTask {
                region: *region,
                result: import_budget_ty(types, result),
            },
            BudgetOpaqueKind::AsyncTaskGroup => OpaqueKind::AsyncTaskGroup,
            BudgetOpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            } => OpaqueKind::AsyncTaskReservation {
                region: *region,
                target_fn: *target_fn,
                type_args: type_args
                    .iter()
                    .map(|a| import_budget_ty(types, a))
                    .collect(),
                params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
                result: import_budget_ty(types, result),
            },
        }),
        BudgetTy::ErrorUnion { ok, err } => TyData::ErrorUnion {
            ok: import_budget_ty(types, ok),
            err: import_budget_ty(types, err),
        },
        BudgetTy::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => TyData::FnPtr {
            params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
            result: import_budget_ty(types, result),
            requires_trust: *requires_trust,
            sync_only: *sync_only,
        },
        BudgetTy::Closure {
            owner,
            id,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params,
            result,
        } => TyData::Closure {
            owner: *owner,
            id: *id,
            owner_args: owner_args
                .iter()
                .map(|a| import_budget_ty(types, a))
                .collect(),
            owner_scope_addrs: owner_scope_addrs.clone(),
            owner_scope_eq: owner_scope_eq.clone(),
            kind: *kind,
            params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
            result: import_budget_ty(types, result),
        },
        BudgetTy::ImplCallable {
            owner,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            params,
            result,
        } => TyData::ImplCallable {
            owner: *owner,
            owner_args: owner_args
                .iter()
                .map(|a| import_budget_ty(types, a))
                .collect(),
            owner_scope_addrs: owner_scope_addrs.clone(),
            owner_scope_eq: owner_scope_eq.clone(),
            kind: *kind,
            params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
            result: import_budget_ty(types, result),
        },
        BudgetTy::OpaqueReturn { owner, owner_args } => TyData::OpaqueReturn {
            owner: *owner,
            owner_args: owner_args
                .iter()
                .map(|a| import_budget_ty(types, a))
                .collect(),
        },
        BudgetTy::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => TyData::Dyn {
            trait_ref: *trait_ref,
            trait_args: trait_args
                .iter()
                .map(|a| import_budget_ty(types, a))
                .collect(),
            trait_regions: trait_regions.clone(),
            assoc_bindings: assoc_bindings
                .iter()
                .map(|(n, t)| (n.clone(), import_budget_ty(types, t)))
                .collect(),
        },
        BudgetTy::DynCallable {
            kind,
            params,
            result,
        } => TyData::DynCallable {
            kind: *kind,
            params: params.iter().map(|p| import_budget_ty(types, p)).collect(),
            result: import_budget_ty(types, result),
        },
        BudgetTy::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => TyData::BoxDyn {
            trait_ref: *trait_ref,
            trait_args: trait_args
                .iter()
                .map(|a| import_budget_ty(types, a))
                .collect(),
            trait_regions: trait_regions.clone(),
            assoc_bindings: assoc_bindings
                .iter()
                .map(|(n, t)| (n.clone(), import_budget_ty(types, t)))
                .collect(),
            context: context.as_deref().map(|c| import_budget_ty(types, c)),
        },
        BudgetTy::Param(p) => TyData::Param(*p),
        BudgetTy::SelfParam => TyData::SelfParam,
        BudgetTy::Assoc {
            base,
            trait_ref,
            name,
        } => TyData::Assoc {
            base: import_budget_ty(types, base),
            trait_ref: *trait_ref,
            name: name.clone(),
        },
        BudgetTy::ArrayConst { element, length } => TyData::ArrayConst {
            element: import_budget_ty(types, element),
            length: import_budget_ty(types, length),
        },
        BudgetTy::ConstParam(p) => TyData::ConstParam(*p),
        BudgetTy::ConstU32(n) => TyData::ConstU32(*n),
        BudgetTy::Type => TyData::Type,
    };
    types.intern(data)
}

fn extract_budget_edges(
    items: &Items<'_>,
    types: &Types,
    thir: &ThirFn,
    fn_span: Span,
    had_error: bool,
) -> (Arc<[BudgetEdge]>, bool) {
    let mut out = Vec::new();
    let mut dedup: HashSet<BudgetEdgeKind> = HashSet::new();
    let mut visited_closures: HashSet<u32> = HashSet::new();
    let mut complete = !had_error;
    extract_budget_edges_expr(
        items,
        types,
        thir,
        &thir.body,
        fn_span,
        &mut visited_closures,
        &mut dedup,
        &mut out,
        &mut complete,
    );
    (Arc::from(out), complete)
}

#[allow(clippy::too_many_arguments)]
fn push_budget_edge(
    kind: BudgetEdgeKind,
    expr_span: Span,
    fn_span: Span,
    dedup: &mut HashSet<BudgetEdgeKind>,
    out: &mut Vec<BudgetEdge>,
) {
    if dedup.insert(kind.clone()) {
        let rel_start = expr_span.start.saturating_sub(fn_span.start);
        let rel_end = expr_span.end.saturating_sub(fn_span.start);
        out.push(BudgetEdge {
            kind,
            rel_start,
            rel_end,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_budget_edges_expr(
    items: &Items<'_>,
    types: &Types,
    thir: &ThirFn,
    expr: &Expr,
    fn_span: Span,
    visited_closures: &mut HashSet<u32>,
    dedup: &mut HashSet<BudgetEdgeKind>,
    out: &mut Vec<BudgetEdge>,
    complete: &mut bool,
) {
    let walk = |e: &Expr,
                visited_closures: &mut HashSet<u32>,
                dedup: &mut HashSet<BudgetEdgeKind>,
                out: &mut Vec<BudgetEdge>,
                complete: &mut bool| {
        extract_budget_edges_expr(
            items,
            types,
            thir,
            e,
            fn_span,
            visited_closures,
            dedup,
            out,
            complete,
        );
    };
    match &expr.kind {
        ExprKind::Call {
            callee,
            type_args,
            scope_addrs,
            scope_args,
            scope_alias_unknown,
            args,
            ..
        } => {
            for a in args {
                walk(a, visited_closures, dedup, out, complete);
            }
            let callee_has_regions = items
                .fns
                .get(callee.0 as usize)
                .is_some_and(|f| !f.region_params.is_empty());
            let b_type_args = type_args
                .iter()
                .map(|&t| export_budget_ty(types, t, 0))
                .collect::<Option<Vec<_>>>();
            let b_arg_tys = if callee_has_regions {
                args.iter()
                    .map(|a| export_budget_ty(types, a.ty, 0))
                    .collect::<Option<Vec<_>>>()
            } else {
                Some(Vec::new())
            };
            if let (Some(bargs), Some(arg_tys)) = (b_type_args, b_arg_tys) {
                let (b_scope_addrs, b_scope_args, b_alias_unknown) = if callee_has_regions {
                    (
                        scope_addrs
                            .iter()
                            .map(|&s| export_scope_addr(types, s))
                            .collect(),
                        scope_args
                            .iter()
                            .map(|&(r, target, _)| (r, target))
                            .collect(),
                        scope_alias_unknown.clone(),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
                push_budget_edge(
                    BudgetEdgeKind::FnCall {
                        callee: *callee,
                        type_args: bargs,
                        arg_tys,
                        scope_addrs: b_scope_addrs,
                        scope_args: b_scope_args,
                        scope_alias_unknown: b_alias_unknown,
                    },
                    expr.span,
                    fn_span,
                    dedup,
                    out,
                );
            } else {
                *complete = false;
            }
        }
        ExprKind::FnRef { func, type_args } => {
            if let Some(bargs) = type_args
                .iter()
                .map(|&t| export_budget_ty(types, t, 0))
                .collect::<Option<Vec<_>>>()
            {
                push_budget_edge(
                    BudgetEdgeKind::FnCall {
                        callee: *func,
                        type_args: bargs,
                        arg_tys: Vec::new(),
                        scope_addrs: Vec::new(),
                        scope_args: Vec::new(),
                        scope_alias_unknown: Vec::new(),
                    },
                    expr.span,
                    fn_span,
                    dedup,
                    out,
                );
            } else {
                *complete = false;
            }
        }
        ExprKind::TraitCall {
            trait_ref,
            trait_args,
            method_args,
            self_ty,
            method,
            args,
        } => {
            for a in args {
                walk(a, visited_closures, dedup, out, complete);
            }
            let bself = export_budget_ty(types, *self_ty, 0);
            let btargs = trait_args
                .iter()
                .map(|&t| export_budget_ty(types, t, 0))
                .collect::<Option<Vec<_>>>();
            let bmargs = method_args
                .iter()
                .map(|&t| export_budget_ty(types, t, 0))
                .collect::<Option<Vec<_>>>();
            if let (Some(self_ty), Some(trait_args), Some(method_args)) = (bself, btargs, bmargs) {
                push_budget_edge(
                    BudgetEdgeKind::TraitCall {
                        trait_ref: *trait_ref,
                        trait_args,
                        method_args,
                        self_ty,
                        method: method.clone(),
                    },
                    expr.span,
                    fn_span,
                    dedup,
                    out,
                );
            } else {
                *complete = false;
            }
        }
        ExprKind::UnsizeDyn {
            expr: inner,
            concrete_ty,
        } => {
            walk(inner, visited_closures, dedup, out, complete);
            if let (Some(c), Some(d)) = (
                export_budget_ty(types, *concrete_ty, 0),
                export_budget_ty(types, expr.ty, 0),
            ) {
                push_budget_edge(
                    BudgetEdgeKind::UnsizeDyn {
                        concrete_ty: c,
                        dyn_ty: d,
                    },
                    expr.span,
                    fn_span,
                    dedup,
                    out,
                );
            } else {
                *complete = false;
            }
        }
        ExprKind::Closure { id, captures } => {
            for c in captures {
                walk(c, visited_closures, dedup, out, complete);
            }
            if visited_closures.insert(id.0)
                && let Some(cl) = thir.closures.get(id.0 as usize)
            {
                walk(&cl.body, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::ClosureFnRef(id) => {
            push_budget_edge(
                BudgetEdgeKind::ClosureFnRef { closure_id: id.0 },
                expr.span,
                fn_span,
                dedup,
                out,
            );
            if visited_closures.insert(id.0)
                && let Some(cl) = thir.closures.get(id.0 as usize)
            {
                walk(&cl.body, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Go {
            closure, captures, ..
        } => {
            for c in captures {
                walk(c, visited_closures, dedup, out, complete);
            }
            if visited_closures.insert(closure.0)
                && let Some(cl) = thir.closures.get(closure.0 as usize)
            {
                walk(&cl.body, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::TaskReserveStart {
            reservation,
            closure,
            captures,
            ..
        } => {
            walk(reservation, visited_closures, dedup, out, complete);
            for c in captures {
                walk(c, visited_closures, dedup, out, complete);
            }
            if visited_closures.insert(closure.0)
                && let Some(cl) = thir.closures.get(closure.0 as usize)
            {
                walk(&cl.body, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Select { arms } => {
            for arm in arms {
                for c in &arm.captures {
                    walk(c, visited_closures, dedup, out, complete);
                }
                if visited_closures.insert(arm.closure.0)
                    && let Some(cl) = thir.closures.get(arm.closure.0 as usize)
                {
                    walk(&cl.body, visited_closures, dedup, out, complete);
                }
                walk(&arm.handler, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Block(stmts) => {
            for s in stmts {
                match s {
                    Stmt::Let { init: e, .. } | Stmt::Expr(e) | Stmt::Defer(e) => {
                        walk(e, visited_closures, dedup, out, complete);
                    }
                }
            }
        }
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            walk(cond, visited_closures, dedup, out, complete);
            walk(then, visited_closures, dedup, out, complete);
            if let Some(o) = otherwise {
                walk(o, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            walk(scrutinee, visited_closures, dedup, out, complete);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    walk(g, visited_closures, dedup, out, complete);
                }
                walk(&arm.body, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::While { cond, body } => {
            walk(cond, visited_closures, dedup, out, complete);
            walk(body, visited_closures, dedup, out, complete);
        }
        ExprKind::Field { base: e, .. }
        | ExprKind::TupleField { base: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::ScopeDeref { ptr: e, .. }
        | ExprKind::ScopePlace { value: e, .. }
        | ExprKind::ScopeTryPlace { value: e, .. }
        | ExprKind::PoolLen { pool: e }
        | ExprKind::ScopeMerge { body: e, .. }
        | ExprKind::ForClose { body: e, .. }
        | ExprKind::CellNew { value: e }
        | ExprKind::CellGet { cell: e }
        | ExprKind::Borrow { place: e, .. }
        | ExprKind::AddrOf { place: e, .. }
        | ExprKind::PtrCast { operand: e }
        | ExprKind::UnsafeBlock(e)
        | ExprKind::SyncBlock(e)
        | ExprKind::SerialBlock { body: e, .. }
        | ExprKind::TaskWait(e)
        | ExprKind::TaskCancel(e)
        | ExprKind::Len(e)
        | ExprKind::Unary { operand: e, .. }
        | ExprKind::Convert { operand: e }
        | ExprKind::ErrorInject { value: e, .. }
        | ExprKind::UnionInject { value: e }
        | ExprKind::Try(e)
        | ExprKind::CtEval(e)
        | ExprKind::ArrayRepeat(e)
        | ExprKind::LabeledBlock(e)
        | ExprKind::Loop(e) => {
            walk(e, visited_closures, dedup, out, complete);
        }
        ExprKind::Index { base: a, index: b }
        | ExprKind::PoolPut { pool: a, value: b }
        | ExprKind::PoolGet {
            pool: a, key: b, ..
        }
        | ExprKind::PoolRemove { pool: a, key: b }
        | ExprKind::CellSet { cell: a, value: b }
        | ExprKind::CellReplace { cell: a, value: b }
        | ExprKind::PtrAdd { ptr: a, count: b }
        | ExprKind::Binary { lhs: a, rhs: b, .. }
        | ExprKind::Logical { lhs: a, rhs: b, .. }
        | ExprKind::Assign {
            place: a, value: b, ..
        }
        | ExprKind::Swap { left: a, right: b }
        | ExprKind::Replace { place: a, value: b } => {
            walk(a, visited_closures, dedup, out, complete);
            walk(b, visited_closures, dedup, out, complete);
        }
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            walk(place, visited_closures, dedup, out, complete);
            if let Some(s) = start {
                walk(s, visited_closures, dedup, out, complete);
            }
            if let Some(e) = end {
                walk(e, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::IndirectCall { callee: head, args }
        | ExprKind::ClosureCall {
            closure: head,
            args,
            ..
        }
        | ExprKind::DynCall {
            object: head, args, ..
        } => {
            walk(head, visited_closures, dedup, out, complete);
            for a in args {
                walk(a, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::ForeignCall { args, .. }
        | ExprKind::Intrinsic { args, .. }
        | ExprKind::Adt { fields: args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::Array(args) => {
            for a in args {
                walk(a, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::TaskTryReserve { group, .. } => {
            if let Some(g) = group {
                walk(g, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Break(_, opt) | ExprKind::Return(opt) => {
            if let Some(e) = opt {
                walk(e, visited_closures, dedup, out, complete);
            }
        }
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::ForeignRef(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::PoolNew
        | ExprKind::TaskScopeNew
        | ExprKind::Continue(_)
        | ExprKind::Trap => {}
    }
}

/// Checks reachable monomorphic function-instance budget against `limits.instances`
/// using the same instantiation rules as `build::Mono`, without running Layer-1
/// IR lowering or safety verification (E7.7 / E7.10).
///
/// Consumes pre-extracted `BudgetEdge`s from freshly inferred functions AND reused
/// `FnSemanticFragment`s (when `item_table_fp` matches). If any reachable function
/// lacks complete edges, restores that function on-demand so reachable instances
/// are never skipped.
#[allow(clippy::too_many_arguments)]
fn check_instance_budget(
    items: &Items<'_>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
    thir_fns: &mut [Option<Rc<ThirFn>>],
    fn_had_error: &mut [bool],
    reused_frags: &mut [Option<Arc<FnSemanticFragment>>],
    fresh_budget_edges: &mut [Option<ExtractedBudgetEdges>],
    tolerant_inferred_fns: &mut usize,
    is_ct_flags: &[bool],
    item_table_fp: Fingerprint,
    limits: Limits,
    cancel: Option<&CancellationToken>,
) -> Result<(), Vec<Diagnostic>> {
    let mut seen_fns: HashSet<MonoFnKey> = HashSet::new();
    let mut seen_closure_fns: HashSet<MonoClosureKey> = HashSet::new();
    let mut seen_dyn_slots: HashSet<(TraitRef, Vec<Ty>, Ty, u32)> = HashSet::new();
    let mut queue: VecDeque<MonoFnKey> = VecDeque::new();
    let mut total_instances = 0usize;

    for (i, f) in items.fns.iter().enumerate() {
        if f.generics.is_empty() && !is_ct_flags[i] {
            let fref = FnRef(i as u32);
            let root_key = canonicalize_mono_fn_key(
                items,
                types,
                limits,
                fref,
                Vec::new(),
                &[],
                &[],
                &[],
                &[],
                None,
            );
            if seen_fns.insert(root_key.clone()) {
                total_instances += 1;
                if total_instances > limits.instances {
                    return Err(vec![Diagnostic::limit(
                        Phase::Types,
                        "too many function instances",
                        Some(f.ast.span),
                    )]);
                }
                queue.push_back(root_key);
            }
        }
    }

    while let Some(caller_key) = queue.pop_front() {
        check_cancel(cancel)?;
        let fref = caller_key.fn_ref;
        let idx = fref.0 as usize;
        if idx >= items.fns.len() {
            continue;
        }
        let fn_span = items.fns[idx].ast.span;
        let edges: Arc<[BudgetEdge]> = if let Some((ref e, _)) = fresh_budget_edges[idx] {
            Arc::clone(e)
        } else if let Some(ref frag) = reused_frags[idx]
            && frag.budget_deps_complete
            && frag.item_table_fp == item_table_fp
        {
            Arc::clone(&frag.instance_deps)
        } else {
            // Fail-closed on-demand restore: never skip a reachable function whose
            // instance dependencies are missing or came from a different item table.
            reused_frags[idx] = None;
            let before = diags.len();
            *tolerant_inferred_fns += 1;
            thir_fns[idx] =
                infer::infer_fn_tolerant(items, types, diags, thir_fns, None, limits, fref)
                    .map(Rc::new);
            let had_err = diags.len() > before;
            fn_had_error[idx] = had_err;
            if let Some(thir) = thir_fns[idx].as_deref() {
                let (e, complete) = extract_budget_edges(items, types, thir, fn_span, had_err);
                fresh_budget_edges[idx] = Some((Arc::clone(&e), complete));
                e
            } else {
                Arc::from([])
            }
        };

        for edge in edges.iter() {
            check_cancel(cancel)?;
            let span = edge.span_in(fn_span);
            match &edge.kind {
                BudgetEdgeKind::FnCall {
                    callee,
                    type_args,
                    arg_tys,
                    scope_addrs,
                    scope_args,
                    scope_alias_unknown,
                } => {
                    if (callee.0 as usize) >= items.fns.len() {
                        continue;
                    }
                    let closed_type_args: Vec<Ty> = type_args
                        .iter()
                        .map(|a| {
                            let imp = import_budget_ty(types, a);
                            close_ty_in_scope_ctx(
                                items,
                                types,
                                imp,
                                fref,
                                &caller_key.args,
                                &caller_key.scope_addrs,
                                &caller_key.scope_eq,
                            )
                        })
                        .collect();
                    if closed_type_args
                        .iter()
                        .any(|&t| ty_is_open_or_err(types, t, 0))
                    {
                        continue;
                    }
                    let callee_has_regions = !items.func(*callee).region_params.is_empty();
                    let key = if callee_has_regions {
                        let closed_arg_tys: Vec<Ty> = arg_tys
                            .iter()
                            .map(|a| {
                                let imp = import_budget_ty(types, a);
                                close_ty_in_scope_ctx(
                                    items,
                                    types,
                                    imp,
                                    fref,
                                    &caller_key.args,
                                    &caller_key.scope_addrs,
                                    &caller_key.scope_eq,
                                )
                            })
                            .collect();
                        let call_addr_specs: Vec<ScopeAddrSpec> =
                            scope_addrs.iter().map(|&s| import_scope_addr(s)).collect();
                        let resolved = resolve_call_scope_context(
                            items,
                            types,
                            limits,
                            fref,
                            &caller_key.scope_addrs,
                            &caller_key.scope_eq,
                            *callee,
                            &closed_type_args,
                            &closed_arg_tys,
                            &call_addr_specs,
                            scope_args,
                            scope_alias_unknown,
                        );
                        canonicalize_mono_fn_key(
                            items,
                            types,
                            limits,
                            *callee,
                            closed_type_args,
                            &resolved.closed_scope_addrs,
                            &resolved.callee_scope_eq,
                            &caller_key.scope_eq,
                            &resolved.seeded_region_map,
                            resolved.unshared_tag,
                        )
                    } else {
                        canonicalize_mono_fn_key(
                            items,
                            types,
                            limits,
                            *callee,
                            closed_type_args,
                            &[],
                            &[],
                            &caller_key.scope_eq,
                            &[],
                            None,
                        )
                    };
                    record_budget_key(
                        key,
                        limits,
                        span,
                        &mut seen_fns,
                        &mut queue,
                        &mut total_instances,
                    )?;
                }
                BudgetEdgeKind::TraitCall {
                    trait_ref,
                    trait_args,
                    method_args,
                    self_ty,
                    method,
                } => {
                    let imported_self = import_budget_ty(types, self_ty);
                    let closed_self = close_ty_in_scope_ctx(
                        items,
                        types,
                        imported_self,
                        fref,
                        &caller_key.args,
                        &caller_key.scope_addrs,
                        &caller_key.scope_eq,
                    );
                    if ty_is_open_or_err(types, closed_self, 0) {
                        continue;
                    }
                    let closed_targs: Vec<Ty> = trait_args
                        .iter()
                        .map(|t| {
                            let imp = import_budget_ty(types, t);
                            close_ty_in_scope_ctx(
                                items,
                                types,
                                imp,
                                fref,
                                &caller_key.args,
                                &caller_key.scope_addrs,
                                &caller_key.scope_eq,
                            )
                        })
                        .collect();
                    let closed_margs: Vec<Ty> = method_args
                        .iter()
                        .map(|t| {
                            let imp = import_budget_ty(types, t);
                            close_ty_in_scope_ctx(
                                items,
                                types,
                                imp,
                                fref,
                                &caller_key.args,
                                &caller_key.scope_addrs,
                                &caller_key.scope_eq,
                            )
                        })
                        .collect();
                    for imp in &items.trait_impls {
                        if imp.trait_ref != *trait_ref {
                            continue;
                        }
                        let Some(mut impl_args) = items.match_impl(imp, closed_self, types) else {
                            continue;
                        };
                        let imp_targs: Vec<Ty> = imp
                            .trait_args
                            .iter()
                            .map(|&t| {
                                let s = types.subst(t, &impl_args);
                                items.normalize_ty(s, types)
                            })
                            .collect();
                        if imp_targs != closed_targs {
                            continue;
                        }
                        if let Some((_, fn_ref)) = imp.methods.iter().find(|(n, _)| n == method) {
                            impl_args.extend(closed_margs);
                            if impl_args.iter().any(|&t| ty_is_open_or_err(types, t, 0)) {
                                break;
                            }
                            let key = canonicalize_mono_fn_key(
                                items,
                                types,
                                limits,
                                *fn_ref,
                                impl_args,
                                &[],
                                &[],
                                &caller_key.scope_eq,
                                &[],
                                None,
                            );
                            record_budget_key(
                                key,
                                limits,
                                span,
                                &mut seen_fns,
                                &mut queue,
                                &mut total_instances,
                            )?;
                            break;
                        }
                    }
                }
                BudgetEdgeKind::ClosureFnRef { closure_id } => {
                    let key = canonicalize_mono_closure_key(
                        items,
                        types,
                        limits,
                        fref,
                        caller_key.args.clone(),
                        &caller_key.scope_addrs,
                        &caller_key.scope_eq,
                        ClosureRef(*closure_id),
                    );
                    if seen_closure_fns.insert(key) {
                        total_instances += 1;
                        if total_instances > limits.instances {
                            return Err(vec![Diagnostic::limit(
                                Phase::Types,
                                "too many function instances",
                                Some(span),
                            )]);
                        }
                    }
                }
                BudgetEdgeKind::UnsizeDyn {
                    concrete_ty,
                    dyn_ty,
                } => {
                    let imp_concrete = import_budget_ty(types, concrete_ty);
                    let closed_concrete = close_ty_in_scope_ctx(
                        items,
                        types,
                        imp_concrete,
                        fref,
                        &caller_key.args,
                        &caller_key.scope_addrs,
                        &caller_key.scope_eq,
                    );
                    let imp_dyn = import_budget_ty(types, dyn_ty);
                    let closed_dyn = close_ty_in_scope_ctx(
                        items,
                        types,
                        imp_dyn,
                        fref,
                        &caller_key.args,
                        &caller_key.scope_addrs,
                        &caller_key.scope_eq,
                    );
                    if ty_is_open_or_err(types, closed_concrete, 0)
                        || ty_is_open_or_err(types, closed_dyn, 0)
                    {
                        continue;
                    }
                    let dyn_inner = if let TyData::Ref { pointee, .. }
                    | TyData::ScopePtr { pointee, .. } =
                        types.data(closed_dyn).clone()
                    {
                        pointee
                    } else {
                        closed_dyn
                    };
                    let (trait_ref, raw_targs) = if let TyData::Dyn {
                        trait_ref,
                        trait_args,
                        ..
                    }
                    | TyData::BoxDyn {
                        trait_ref,
                        trait_args,
                        ..
                    } = types.data(dyn_inner).clone()
                    {
                        (trait_ref, trait_args)
                    } else {
                        continue;
                    };
                    let closed_targs: Vec<Ty> = raw_targs
                        .into_iter()
                        .map(|t| items.normalize_ty(t, types))
                        .collect();
                    let Some(tdecl) = items.traits.get(trait_ref.0 as usize) else {
                        continue;
                    };
                    for imp in &items.trait_impls {
                        if imp.trait_ref != trait_ref {
                            continue;
                        }
                        let Some(impl_args) = items.match_impl(imp, closed_concrete, types) else {
                            continue;
                        };
                        let imp_targs: Vec<Ty> = imp
                            .trait_args
                            .iter()
                            .map(|&t| {
                                let s = types.subst(t, &impl_args);
                                items.normalize_ty(s, types)
                            })
                            .collect();
                        if imp_targs != closed_targs {
                            continue;
                        }
                        for (slot_idx, mdecl) in tdecl.methods.iter().enumerate() {
                            if let Some((_, fn_ref)) =
                                imp.methods.iter().find(|(n, _)| n == &mdecl.name)
                                && seen_dyn_slots.insert((
                                    trait_ref,
                                    closed_targs.clone(),
                                    closed_concrete,
                                    slot_idx as u32,
                                ))
                            {
                                total_instances += 1;
                                if total_instances > limits.instances {
                                    return Err(vec![Diagnostic::limit(
                                        Phase::Types,
                                        "too many function instances",
                                        Some(span),
                                    )]);
                                }
                                // Enqueue method body so callees inside the vtable method are counted.
                                let body_key = canonicalize_mono_fn_key(
                                    items,
                                    types,
                                    limits,
                                    *fn_ref,
                                    impl_args.clone(),
                                    &[],
                                    &[],
                                    &[],
                                    &[],
                                    None,
                                );
                                if seen_fns.insert(body_key.clone()) {
                                    queue.push_back(body_key);
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    Ok(())
}

fn record_budget_key(
    key: MonoFnKey,
    limits: Limits,
    span: Span,
    seen_fns: &mut HashSet<MonoFnKey>,
    queue: &mut VecDeque<MonoFnKey>,
    total_instances: &mut usize,
) -> Result<(), Vec<Diagnostic>> {
    if seen_fns.insert(key.clone()) {
        *total_instances += 1;
        if *total_instances > limits.instances {
            return Err(vec![Diagnostic::limit(
                Phase::Types,
                "too many function instances",
                Some(span),
            )]);
        }
        queue.push_back(key);
    }
    Ok(())
}

fn ty_is_open_or_err(types: &Types, ty: Ty, depth: usize) -> bool {
    if depth > 24 {
        return false;
    }
    let r = types.shallow(ty);
    let d = depth + 1;
    match types.data(r).clone() {
        TyData::Param(_)
        | TyData::SelfParam
        | TyData::ConstParam(_)
        | TyData::Var(_)
        | TyData::Error => true,
        TyData::Adt { args, .. } => args.iter().any(|&a| ty_is_open_or_err(types, a, d)),
        TyData::Tuple(elems) => elems.iter().any(|&e| ty_is_open_or_err(types, e, d)),
        TyData::Union { members, .. } => members.iter().any(|&m| ty_is_open_or_err(types, m, d)),
        TyData::Array { element, .. } | TyData::Slice(element) => {
            ty_is_open_or_err(types, element, d)
        }
        TyData::ArrayConst { element, length } => {
            ty_is_open_or_err(types, element, d) || ty_is_open_or_err(types, length, d)
        }
        TyData::Ref { pointee, .. }
        | TyData::ScopePtr { pointee, .. }
        | TyData::RawPtr { pointee, .. } => ty_is_open_or_err(types, pointee, d),
        TyData::ErrorUnion { ok, err } => {
            ty_is_open_or_err(types, ok, d) || ty_is_open_or_err(types, err, d)
        }
        TyData::FnPtr { params, result, .. }
        | TyData::Closure { params, result, .. }
        | TyData::ImplCallable { params, result, .. }
        | TyData::DynCallable { params, result, .. } => {
            params.iter().any(|&p| ty_is_open_or_err(types, p, d))
                || ty_is_open_or_err(types, result, d)
        }
        TyData::OpaqueReturn { owner_args, .. } => {
            owner_args.iter().any(|&a| ty_is_open_or_err(types, a, d))
        }
        TyData::Dyn { trait_args, .. } | TyData::BoxDyn { trait_args, .. } => {
            trait_args.iter().any(|&a| ty_is_open_or_err(types, a, d))
        }
        TyData::Assoc { base, .. } => ty_is_open_or_err(types, base, d),
        TyData::Opaque(ok) => match ok {
            OpaqueKind::Mutex(t)
            | OpaqueKind::MutexGuard(t)
            | OpaqueKind::Pool(t)
            | OpaqueKind::Cell(t)
            | OpaqueKind::Vec(t)
            | OpaqueKind::VecIntoIter(t)
            | OpaqueKind::AsyncTask { result: t, .. }
            | OpaqueKind::AsyncTaskReservation { result: t, .. } => ty_is_open_or_err(types, t, d),
            OpaqueKind::ForeignCallback { params, result } => {
                params.iter().any(|&p| ty_is_open_or_err(types, p, d))
                    || ty_is_open_or_err(types, result, d)
            }
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::PoolKey(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup => false,
        },
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::ConstU32(_)
        | TyData::Type => false,
    }
}

/// Fingerprints the `Items` index tables (`fns`, `adts`, `traits`, `trait_impls`)
/// so `FnRef`/`AdtRef`/`TraitRef` indices stored inside `FnSemanticFragment::instance_deps`
/// are only replayed against an identical item table (E7.10).
fn compute_item_table_fp(items: &Items<'_>) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-SEM-ITEMS-V1\0");
    h.update(&(items.fns.len() as u64).to_le_bytes());
    for f in &items.fns {
        h.update(&f.module.0.to_le_bytes());
        h.update(f.name.as_bytes());
        h.update(b"\0");
        h.update(&(f.generics.len() as u32).to_le_bytes());
        h.update(&(f.region_params.len() as u32).to_le_bytes());
    }
    h.update(&(items.adts.len() as u64).to_le_bytes());
    for a in &items.adts {
        h.update(&a.module.0.to_le_bytes());
        h.update(a.name.as_bytes());
        h.update(b"\0");
    }
    h.update(&(items.traits.len() as u64).to_le_bytes());
    for t in &items.traits {
        h.update(&t.module.0.to_le_bytes());
        h.update(t.name.as_bytes());
        h.update(b"\0");
        h.update(&(t.methods.len() as u32).to_le_bytes());
    }
    h.update(&(items.trait_impls.len() as u64).to_le_bytes());
    for imp in &items.trait_impls {
        h.update(&imp.trait_ref.0.to_le_bytes());
        h.update(&(imp.methods.len() as u32).to_le_bytes());
    }
    h.digest()
}

fn compute_program_sigs_fp(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'_>,
    is_ct_flags: &[bool],
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-SEM-SIGS-V2\0");
    h.update(&(modules.len() as u64).to_le_bytes());
    for m in modules {
        h.update(m.path.as_bytes());
        h.update(b"\0");
        h.update(&(m.ast.items.len() as u64).to_le_bytes());
        for item in &m.ast.items {
            hash_item_signature(&mut h, item);
        }
    }
    h.update(&compute_item_table_fp(items).0);
    h.update(&(items.fns.len() as u64).to_le_bytes());
    for (i, fdecl) in items.fns.iter().enumerate() {
        h.update(fdecl.name.as_bytes());
        h.update(b"\0");
        h.update(&[
            u8::from(is_ct_flags[i]),
            u8::from(fdecl.opaque_return_bounds.is_some()),
        ]);
        if is_ct_flags[i] || fdecl.opaque_return_bounds.is_some() {
            let printed = zil_syntax::print::print_function(fdecl.ast);
            h.update(printed.as_bytes());
            h.update(b"\0");
        }
    }
    h.digest()
}

pub(crate) fn program_sigs_match(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'_>,
    is_ct_flags: &[bool],
    prev: &SemanticIndex,
) -> (bool, Fingerprint) {
    let fp = compute_program_sigs_fp(modules, items, is_ct_flags);
    (fp == prev.program_sigs_fp, fp)
}

fn hash_attributes(h: &mut FingerprintBuilder, attrs: &[ast::Attribute]) {
    h.update(&(attrs.len() as u32).to_le_bytes());
    for a in attrs {
        for seg in &a.path {
            h.update(seg.as_bytes());
            h.update(b".");
        }
        h.update(b"\0");
        if let Some(s) = &a.string_value {
            h.update(s.as_bytes());
        }
        h.update(b"\0");
        h.update(&(a.arguments.len() as u32).to_le_bytes());
        for arg in &a.arguments {
            h.update(zil_syntax::print::print_expr(arg).as_bytes());
            h.update(b"\0");
        }
    }
}

fn hash_generics(h: &mut FingerprintBuilder, generics: &[ast::GenericParam]) {
    h.update(&(generics.len() as u32).to_le_bytes());
    for g in generics {
        h.update(g.name.as_bytes());
        h.update(b"\0");
        match &g.kind {
            ast::GenericParamKind::Type(bounds) => {
                h.update(b"T");
                h.update(&(bounds.len() as u32).to_le_bytes());
                for b in bounds {
                    h.update(zil_syntax::print::print_type(b).as_bytes());
                    h.update(b"+");
                }
            }
            ast::GenericParamKind::Scope => h.update(b"S"),
            ast::GenericParamKind::Const(ty) => {
                h.update(b"C");
                h.update(zil_syntax::print::print_type(ty).as_bytes());
            }
        }
        h.update(b"\0");
    }
}

fn hash_where_clause(h: &mut FingerprintBuilder, where_clause: &[ast::BoundClause]) {
    h.update(&(where_clause.len() as u32).to_le_bytes());
    for wc in where_clause {
        match &wc.subject {
            ast::BoundSubject::Type(t) => {
                h.update(b"T");
                h.update(zil_syntax::print::print_type(t).as_bytes());
            }
            ast::BoundSubject::Scope(s) => {
                h.update(b"S");
                h.update(s.as_bytes());
            }
        }
        h.update(b":");
        for b in &wc.bounds {
            h.update(zil_syntax::print::print_type(b).as_bytes());
            h.update(b"+");
        }
        if let Some(sb) = &wc.scope_bound {
            h.update(b"@");
            h.update(sb.as_bytes());
        }
        h.update(b"\0");
    }
}

fn hash_item_signature(h: &mut FingerprintBuilder, item: &ast::Item) {
    h.update(&[u8::from(item.public)]);
    hash_attributes(h, &item.attributes);
    match &item.kind {
        ast::ItemKind::Function(f) => {
            h.update(b"F\0");
            hash_fn_signature(h, f);
        }
        ast::ItemKind::Aggregate(agg) => {
            h.update(b"A\0");
            h.update(format!("{:?}:{:?}\0", agg.kind, agg.scope_addr).as_bytes());
            h.update(agg.name.as_bytes());
            h.update(b"\0");
            hash_generics(h, &agg.generics);
            h.update(&(agg.fields.len() as u64).to_le_bytes());
            for field in &agg.fields {
                h.update(&[
                    u8::from(field.public),
                    u8::from(field.ghost),
                    u8::from(field.default.is_some()),
                ]);
                hash_attributes(h, &field.attributes);
                h.update(field.name.as_bytes());
                h.update(b":");
                h.update(zil_syntax::print::print_type(&field.ty).as_bytes());
                if let Some(def) = &field.default {
                    h.update(b"=");
                    h.update(zil_syntax::print::print_expr(def).as_bytes());
                }
                h.update(b"\0");
            }
            h.update(&(agg.methods.len() as u64).to_le_bytes());
            for m in &agg.methods {
                hash_item_signature(h, m);
            }
        }
        ast::ItemKind::Impl(imp) => {
            h.update(b"I\0");
            hash_generics(h, &imp.generics);
            if let Some(tr) = &imp.trait_type {
                h.update(zil_syntax::print::print_type(tr).as_bytes());
            }
            h.update(b"\0");
            h.update(zil_syntax::print::print_type(&imp.target).as_bytes());
            h.update(b"\0");
            hash_where_clause(h, &imp.where_clause);
            h.update(&(imp.members.len() as u64).to_le_bytes());
            for m in &imp.members {
                hash_item_signature(h, m);
            }
        }
        ast::ItemKind::Import(_)
        | ast::ItemKind::Enum(_)
        | ast::ItemKind::Trait(_)
        | ast::ItemKind::TypeAlias(_)
        | ast::ItemKind::Const(_)
        | ast::ItemKind::Extern { .. }
        | ast::ItemKind::Meta(_) => {
            h.update(b"O\0");
            h.update(zil_syntax::print::print_item(item).as_bytes());
            h.update(b"\0");
        }
    }
}

fn hash_contract(h: &mut FingerprintBuilder, contract: &ast::Contract) {
    h.update(b"WC\0");
    h.update(&(contract.items.len() as u32).to_le_bytes());
    for item in &contract.items {
        match item {
            ast::ContractItem::Sync(_) => h.update(b"S\0"),
            ast::ContractItem::Trust(_) => h.update(b"T\0"),
            ast::ContractItem::Access(access) => {
                h.update(b"A");
                match &access.scope {
                    ast::AccessTarget::SelfReceiver => h.update(b"self\0"),
                    ast::AccessTarget::Scope(sr) => {
                        h.update(b"@");
                        h.update(&(sr.path.len() as u32).to_le_bytes());
                        for seg in &sr.path {
                            h.update(seg.as_bytes());
                            h.update(b".");
                        }
                        h.update(b"\0");
                    }
                }
                match &access.mode {
                    ast::AccessMode::Read => h.update(b"^\0"),
                    ast::AccessMode::Write => h.update(b"~\0"),
                    ast::AccessMode::Fields(fields) => {
                        h.update(b"{");
                        h.update(&(fields.len() as u32).to_le_bytes());
                        for f in fields {
                            match f {
                                ast::FieldAccess::Place(_) => h.update(b"@\0"),
                                ast::FieldAccess::Field {
                                    path,
                                    wildcard,
                                    unique,
                                    ..
                                } => {
                                    h.update(&[u8::from(*wildcard), u8::from(*unique)]);
                                    h.update(&(path.len() as u32).to_le_bytes());
                                    for seg in path {
                                        h.update(seg.as_bytes());
                                        h.update(b".");
                                    }
                                    h.update(b"\0");
                                }
                            }
                        }
                        h.update(b"}\0");
                    }
                }
            }
        }
    }
}

fn hash_fn_signature(h: &mut FingerprintBuilder, f: &ast::Function) {
    h.update(f.name.as_bytes());
    h.update(b"\0");
    hash_generics(h, &f.generics);
    h.update(&(f.params.len() as u32).to_le_bytes());
    for p in &f.params {
        h.update(&[u8::from(p.mutable), u8::from(p.ghost)]);
        hash_attributes(h, &p.attributes);
        h.update(p.name.as_bytes());
        h.update(b":");
        h.update(zil_syntax::print::print_type(&p.ty).as_bytes());
        h.update(b"\0");
    }
    if let Some(rt) = &f.return_type {
        h.update(zil_syntax::print::print_type(rt).as_bytes());
    }
    h.update(b"\0");
    hash_where_clause(h, &f.where_clause);
    if let Some(contract) = &f.with_contract {
        hash_contract(h, contract);
    }
    h.update(b"\0");
}

fn compute_unique_fn_keys(items: &Items<'_>) -> Vec<Option<String>> {
    let mut counts: HashMap<&str, usize> = HashMap::with_capacity(items.fns.len());
    for f in &items.fns {
        *counts.entry(f.name.as_str()).or_insert(0) += 1;
    }
    items
        .fns
        .iter()
        .map(|f| (counts.get(f.name.as_str()).copied() == Some(1)).then(|| f.name.clone()))
        .collect()
}

fn collect_fn_attrs_by_span<'a>(
    modules: &[SemanticModuleInput<'a>],
    fn_count: usize,
) -> HashMap<Span, (bool, &'a [ast::Attribute])> {
    let mut attrs_by_span: HashMap<Span, (bool, &'a [ast::Attribute])> =
        HashMap::with_capacity(fn_count);
    for m in modules {
        for item in &m.ast.items {
            match &item.kind {
                ast::ItemKind::Function(f) => {
                    attrs_by_span.insert(f.span, (item.public, item.attributes.as_slice()));
                }
                ast::ItemKind::Aggregate(agg) => {
                    for mi in &agg.methods {
                        if let ast::ItemKind::Function(f) = &mi.kind {
                            attrs_by_span.insert(f.span, (mi.public, mi.attributes.as_slice()));
                        }
                    }
                }
                ast::ItemKind::Impl(imp) => {
                    for mi in &imp.members {
                        if let ast::ItemKind::Function(f) = &mi.kind {
                            attrs_by_span.insert(f.span, (mi.public, mi.attributes.as_slice()));
                        }
                    }
                }
                ast::ItemKind::Trait(tr) => {
                    for mi in &tr.members {
                        if let ast::ItemKind::Function(f) = &mi.kind {
                            attrs_by_span.insert(f.span, (mi.public, mi.attributes.as_slice()));
                        }
                    }
                }
                ast::ItemKind::Import(_)
                | ast::ItemKind::Enum(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }
    attrs_by_span
}

fn compute_fn_ast_fps_lazy(
    items: &Items<'_>,
    attrs_by_span: &HashMap<Span, (bool, &[ast::Attribute])>,
    reused_frags: &[Option<Arc<FnSemanticFragment>>],
) -> Vec<Fingerprint> {
    items
        .fns
        .iter()
        .enumerate()
        .map(|(i, fdecl)| {
            if let Some(pf) = reused_frags[i].as_deref() {
                return pf.runtime_ast_fp;
            }
            let (public, attrs) = attrs_by_span
                .get(&fdecl.ast.span)
                .copied()
                .unwrap_or((false, &[]));
            observed::compute_fn_runtime_ast_fp(public, attrs, fdecl.ast)
        })
        .collect()
}

fn compute_fn_text_fps(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'_>,
    attrs_by_span: &HashMap<Span, (bool, &[ast::Attribute])>,
) -> Vec<Fingerprint> {
    let texts: HashMap<FileId, &str> = modules.iter().map(|m| (m.file_id, m.text)).collect();
    items
        .fns
        .iter()
        .map(|fdecl| {
            let sp = fdecl.ast.span;
            let (public, attrs) = attrs_by_span.get(&sp).copied().unwrap_or((false, &[]));
            let mut h = FingerprintBuilder::new();
            h.update(b"ZIL-FN-TEXT-V2\0");
            h.update(&[u8::from(public)]);
            hash_attributes(&mut h, attrs);
            if let Some(txt) = texts.get(&sp.file)
                && let Some(slice) = txt.get(sp.start..sp.end)
            {
                h.update(slice.as_bytes());
            } else {
                h.update(&(sp.start as u64).to_le_bytes());
                h.update(&(sp.end as u64).to_le_bytes());
            }
            h.digest()
        })
        .collect()
}

fn fnv1a_32(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in s.as_bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn best_tightest_across<'a, T>(
    top: Option<&'a [T]>,
    frags: &[&'a FnSemanticFragment],
    frag_slice: impl Fn(&'a FnSemanticFragment) -> &'a [T],
    get_span: impl Fn(&T) -> Span,
    offset: usize,
) -> Option<&'a T> {
    let check_slice = |best: &mut Option<(usize, &'a T)>, slice: &'a [T], inclusive: bool| {
        for item in slice {
            let sp = get_span(item);
            let hit = if inclusive {
                !is_empty_span(sp) && span_contains_inclusive(sp, offset)
            } else {
                span_contains(sp, offset)
            };
            if hit {
                let len = span_len(sp);
                if best.is_none_or(|(b, _)| len < b) {
                    *best = Some((len, item));
                }
            }
        }
    };
    let mut best: Option<(usize, &'a T)> = None;
    if let Some(t) = top {
        check_slice(&mut best, t, false);
    }
    for f in frags {
        check_slice(&mut best, frag_slice(f), false);
    }
    if best.is_some() {
        return best.map(|(_, item)| item);
    }
    if let Some(t) = top {
        check_slice(&mut best, t, true);
    }
    for f in frags {
        check_slice(&mut best, frag_slice(f), true);
    }
    best.map(|(_, item)| item)
}

struct IndexBuilder<'a, 'm> {
    modules: &'a [SemanticModuleInput<'m>],
    file_texts: HashMap<FileId, &'m str>,
    file_name_spans: HashMap<FileId, &'m zil_syntax::SyntaxNameSpans>,
    mod_file_ids: Vec<FileId>,
    items: &'a Items<'a>,
    types: &'a mut Types,
    thir_fns: &'a [Option<Rc<ThirFn>>],
    fn_receivers: &'a [HashMap<Span, Ty>],
    item_table_fp: Fingerprint,
    fn_keys: Vec<Option<String>>,
    fn_ast_fps: Vec<Fingerprint>,
    fn_text_fps: Vec<Fingerprint>,
    fn_had_error: Vec<bool>,
    reused_frags: Vec<Option<Arc<FnSemanticFragment>>>,
    fresh_budget_edges: Vec<Option<ExtractedBudgetEdges>>,
    active_frag: Option<FnSemanticFragment>,
    active_expr_tys: HashMap<Span, Ty>,
    active_adt_record_spans: HashMap<Span, (AdtRef, u32)>,
    active_pat_adt_spans: HashMap<Span, (AdtRef, u32)>,
    active_local_ty_scopes: Vec<(String, Span, usize, u32, Ty)>,
    active_scope_depth: u32,
    active_closure_stack: Vec<ClosureRef>,
    top_id_counts: HashMap<(String, SymbolKind, String), u64>,
    fn_parent_gmap: HashMap<Span, HashMap<String, SymbolId>>,
    index: SemanticIndex,
    /// Lookup tables from internal typeck IDs to canonical SymbolIds.
    mod_symbols: Vec<SymbolId>,
    import_alias_symbols: HashMap<(ModIdx, String), SymbolId>,
    fn_symbols: Vec<SymbolId>,
    adt_symbols: Vec<SymbolId>,
    variant_symbols: HashMap<(AdtRef, u32), SymbolId>,
    field_symbols: HashMap<(AdtRef, u32, u32), SymbolId>,
    trait_symbols: Vec<SymbolId>,
    trait_method_symbols: HashMap<(TraitRef, String), SymbolId>,
    foreign_symbols: Vec<SymbolId>,
    const_symbols: Vec<SymbolId>,
    type_alias_symbols: HashMap<(ModIdx, u32), SymbolId>,
    /// Map from `FnRef` -> owning ADT or Trait container name (if method).
    fn_containers: HashMap<FnRef, String>,
    /// Map from `(AdtRef, variant_idx, field_idx)` -> field declaration span from AST.
    field_ast_spans: HashMap<(AdtRef, u32, u32), Span>,
    /// Map from `(AdtRef, variant_idx)` -> variant declaration span from AST.
    variant_ast_spans: HashMap<(AdtRef, u32), Span>,
    /// Map from `(TraitRef, method_name)` -> method declaration span from AST.
    trait_method_ast_spans: HashMap<(TraitRef, String), Span>,
}

impl<'a, 'm> IndexBuilder<'a, 'm> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        modules: &'a [SemanticModuleInput<'m>],
        items: &'a Items<'a>,
        types: &'a mut Types,
        thir_fns: &'a [Option<Rc<ThirFn>>],
        fn_receivers: &'a [HashMap<Span, Ty>],
        program_sigs_fp: Fingerprint,
        item_table_fp: Fingerprint,
        fn_keys: Vec<Option<String>>,
        fn_ast_fps: Vec<Fingerprint>,
        fn_text_fps: Vec<Fingerprint>,
        fn_had_error: Vec<bool>,
        reused_frags: Vec<Option<Arc<FnSemanticFragment>>>,
        fresh_budget_edges: Vec<Option<ExtractedBudgetEdges>>,
    ) -> Self {
        let mut file_texts = HashMap::with_capacity(modules.len());
        let mut file_name_spans = HashMap::with_capacity(modules.len());
        let mut mod_file_ids = Vec::with_capacity(modules.len());
        for m in modules {
            file_texts.insert(m.file_id, m.text);
            file_name_spans.insert(m.file_id, m.name_spans);
            mod_file_ids.push(m.file_id);
        }
        Self {
            modules,
            file_texts,
            file_name_spans,
            mod_file_ids,
            items,
            types,
            thir_fns,
            fn_receivers,
            item_table_fp,
            fn_keys,
            fn_ast_fps,
            fn_text_fps,
            fn_had_error,
            reused_frags,
            fresh_budget_edges,
            active_frag: None,
            active_expr_tys: HashMap::new(),
            active_adt_record_spans: HashMap::new(),
            active_pat_adt_spans: HashMap::new(),
            active_local_ty_scopes: Vec::new(),
            active_scope_depth: 0,
            active_closure_stack: Vec::new(),
            top_id_counts: HashMap::new(),
            fn_parent_gmap: HashMap::new(),
            index: SemanticIndex {
                program_sigs_fp,
                ..SemanticIndex::default()
            },
            mod_symbols: Vec::new(),
            import_alias_symbols: HashMap::new(),
            fn_symbols: Vec::new(),
            adt_symbols: Vec::new(),
            variant_symbols: HashMap::new(),
            field_symbols: HashMap::new(),
            trait_symbols: Vec::new(),
            trait_method_symbols: HashMap::new(),
            foreign_symbols: Vec::new(),
            const_symbols: Vec::new(),
            type_alias_symbols: HashMap::new(),
            fn_containers: HashMap::new(),
            field_ast_spans: HashMap::new(),
            variant_ast_spans: HashMap::new(),
            trait_method_ast_spans: HashMap::new(),
        }
    }

    fn text_for(&self, file: FileId) -> &'m str {
        self.file_texts.get(&file).copied().unwrap_or("")
    }

    fn name_spans(&self, file: FileId) -> Option<&'m zil_syntax::SyntaxNameSpans> {
        self.file_name_spans.get(&file).copied()
    }

    fn is_shorthand_pun(&self, span: Span) -> bool {
        self.name_spans(span.file)
            .is_some_and(|ns| ns.shorthand_puns.contains(&span))
    }

    /// Exact parser-emitted identifier token span for a declaration/field/variant/param/generic.
    fn decl_span(&self, owner: Span) -> Span {
        self.name_spans(owner.file)
            .and_then(|ns| ns.decl_names.get(&owner).copied())
            .unwrap_or(owner)
    }

    /// Exact parser-emitted identifier token span for a member expression (`obj.field`).
    fn member_span(&self, expr_span: Span) -> Span {
        self.name_spans(expr_span.file)
            .and_then(|ns| ns.member_names.get(&expr_span).copied())
            .unwrap_or(expr_span)
    }

    /// Exact parser-emitted `(target_ident_span, optional_qualifier_span)` for a call expression.
    fn call_target_and_qualifier(&self, call_span: Span) -> (Span, Option<Span>) {
        self.name_spans(call_span.file)
            .and_then(|ns| ns.call_target_and_qualifier(call_span))
            .unwrap_or((call_span, None))
    }

    /// Exact parser-emitted `(target_ident_span, optional_qualifier_span)` for a path/member head.
    fn expr_head_target_and_qualifier(&self, head_span: Span) -> (Span, Option<Span>) {
        self.name_spans(head_span.file)
            .map(|ns| ns.expr_head_target_and_qualifier(head_span))
            .unwrap_or((head_span, None))
    }

    /// Exact parser-emitted ADT construction head expression span (`Point {..}`, `Color.Red(1)`).
    fn adt_expr_head(&self, expr_span: Span) -> Span {
        self.name_spans(expr_span.file)
            .map(|ns| ns.adt_expr_head(expr_span))
            .unwrap_or(expr_span)
    }

    /// Walks parser-recorded `Member` chains from right to left to obtain exact
    /// `(token_span, token_text)` pairs in left-to-right order without raw string scanning.
    fn expr_path_segments(&self, mut span: Span) -> Vec<(Span, &'m str)> {
        let mut rev = Vec::new();
        let text = self.text_for(span.file);
        let ns = self.name_spans(span.file);
        for _ in 0..16 {
            if let Some(ns) = ns {
                span = ns.unwrap_type_apply(span);
                if let Some(&member_span) = ns.member_names.get(&span) {
                    if let Some(tok) = text.get(member_span.start..member_span.end) {
                        rev.push((member_span, tok));
                    }
                    if let Some(&obj_span) = ns.member_objects.get(&span) {
                        span = obj_span;
                        continue;
                    }
                    break;
                }
            }
            if let Some(tok) = text.get(span.start..span.end) {
                rev.push((span, tok));
            }
            break;
        }
        rev.reverse();
        rev
    }

    fn mod_path(&self, m: ModIdx) -> String {
        self.items
            .modules
            .get(m.0 as usize)
            .map(|ms| ms.path.clone())
            .unwrap_or_default()
    }

    fn mod_container(&self, m: ModIdx) -> Option<String> {
        let p = self.mod_path(m);
        if p.is_empty() {
            None
        } else {
            Some(format!("module {p}"))
        }
    }

    /// Allocates a deterministic, span-independent top-level [`SymbolId`] so
    /// reused [`FnSemanticFragment`]s remain valid when declarations move in source files.
    fn next_top_symbol_id(
        &mut self,
        module_path: String,
        kind: SymbolKind,
        qualified_name: String,
    ) -> SymbolId {
        let key = (module_path.clone(), kind, qualified_name.clone());
        let slot = self.top_id_counts.entry(key).or_insert(0);
        let disambiguator = *slot;
        *slot += 1;
        SymbolId {
            module_path,
            kind,
            qualified_name,
            disambiguator,
        }
    }

    fn lookup_symbol(&self, id: &SymbolId) -> Option<&SymbolRecord> {
        self.index.top_symbols.get(id).or_else(|| {
            self.active_frag
                .as_ref()
                .and_then(|f| f.local_symbols.get(id))
        })
    }

    fn register_symbol(&mut self, record: SymbolRecord, register_decl_span: bool) {
        if let Some(frag) = &mut self.active_frag {
            if register_decl_span && !is_empty_span(record.location.selection_span) {
                frag.decls
                    .push((record.location.selection_span, record.id.clone()));
            }
            frag.local_symbols.insert(record.id.clone(), record);
            return;
        }
        if register_decl_span && !is_empty_span(record.location.selection_span) {
            self.index
                .top_decls_by_file
                .entry(record.location.file)
                .or_default()
                .push((record.location.selection_span, record.id.clone()));
        }
        self.index.top_symbols.insert(record.id.clone(), record);
    }

    fn add_ref(&mut self, entry: ReferenceEntry) {
        if is_empty_span(entry.origin_span) {
            return;
        }
        if let Some(frag) = &mut self.active_frag {
            frag.refs.push(entry);
            return;
        }
        self.index
            .top_refs_by_file
            .entry(entry.origin_span.file)
            .or_default()
            .push(entry);
    }

    fn add_expr_ty(&mut self, entry: TypedSpanEntry) {
        if is_empty_span(entry.span) {
            return;
        }
        if let Some(frag) = &mut self.active_frag {
            frag.types.push(entry);
        }
    }

    fn collect_all_declarations(
        &mut self,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), Vec<Diagnostic>> {
        // 0. Pre-index field, variant & trait-method spans from AST so IR decls require zero extra bytes.
        for (mod_idx, m) in self.modules.iter().enumerate() {
            let midx = ModIdx(mod_idx as u32);
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Aggregate(agg) => {
                        if let Some(ItemRef::Adt(adt_ref)) = self
                            .items
                            .lookup_item(midx, std::slice::from_ref(&agg.name))
                        {
                            for (fi, f) in agg.fields.iter().enumerate() {
                                self.field_ast_spans.insert((adt_ref, 0, fi as u32), f.span);
                            }
                        }
                    }
                    ast::ItemKind::Enum(en) => {
                        if let Some(ItemRef::Adt(adt_ref)) =
                            self.items.lookup_item(midx, std::slice::from_ref(&en.name))
                        {
                            for (vi, v) in en.variants.iter().enumerate() {
                                self.variant_ast_spans.insert((adt_ref, vi as u32), v.span);
                                match &v.fields {
                                    ast::VariantFields::Unit => {}
                                    ast::VariantFields::Tuple(tf) => {
                                        for (fi, f) in tf.iter().enumerate() {
                                            self.field_ast_spans
                                                .insert((adt_ref, vi as u32, fi as u32), f.span);
                                        }
                                    }
                                    ast::VariantFields::Record(rf) => {
                                        for (fi, f) in rf.iter().enumerate() {
                                            self.field_ast_spans
                                                .insert((adt_ref, vi as u32, fi as u32), f.span);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ast::ItemKind::Trait(tr) => {
                        if let Some(ItemRef::Trait(tr_ref)) =
                            self.items.lookup_item(midx, std::slice::from_ref(&tr.name))
                        {
                            for member in &tr.members {
                                if let ast::ItemKind::Function(mf) = &member.kind {
                                    self.trait_method_ast_spans
                                        .insert((tr_ref, mf.name.clone()), mf.span);
                                }
                            }
                        }
                    }
                    ast::ItemKind::Import(_)
                    | ast::ItemKind::Function(_)
                    | ast::ItemKind::Impl(_)
                    | ast::ItemKind::TypeAlias(_)
                    | ast::ItemKind::Const(_)
                    | ast::ItemKind::Extern { .. }
                    | ast::ItemKind::Meta(_) => {}
                }
            }
        }

        // 1. Modules
        for (i, m) in self.modules.iter().enumerate() {
            let mod_path = self.mod_path(ModIdx(i as u32));
            let display_name = if mod_path.is_empty() {
                "main".to_owned()
            } else {
                mod_path.clone()
            };
            let id = SymbolId {
                module_path: mod_path.clone(),
                kind: SymbolKind::Module,
                qualified_name: display_name.clone(),
                disambiguator: 0,
            };
            let loc = SymbolLocation {
                file: m.file_id,
                full_span: Span::new(m.file_id, 0, 0),
                selection_span: Span::new(m.file_id, 0, 0),
            };
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: display_name.clone(),
                    location: loc,
                    label: format!("module {display_name}"),
                    ty: format!("module {display_name}"),
                    container: None,
                    mutable: false,
                },
                false,
            );
            self.mod_symbols.push(id);
        }

        // 2. Method container mapping (inline methods, inherent impls, trait impls).
        for adt in &self.items.adts {
            let container = format!("{} {}", adt_kind_kw(adt.kind), adt.name);
            for m in &adt.methods {
                self.fn_containers.insert(m.fn_ref, container.clone());
            }
        }
        for imp in &self.items.inherent_impls {
            let target_str = format_ty(self.items, self.types, imp.target, &imp.generics);
            let container = format!("impl {target_str}");
            for m in &imp.methods {
                self.fn_containers.insert(m.fn_ref, container.clone());
            }
        }
        for imp in &self.items.trait_impls {
            let tr_name = self.items.trait_decl(imp.trait_ref).name.clone();
            let target_str = format_ty(self.items, self.types, imp.target, &imp.generics);
            let container = format!("impl {tr_name} for {target_str}");
            for (_, fref) in &imp.methods {
                self.fn_containers.insert(*fref, container.clone());
            }
        }

        check_cancel(cancel)?;

        // 3. ADTs (Structs / Enums), Variants, and Fields
        for (i, adt) in self.items.adts.iter().enumerate() {
            let adt_ref = AdtRef(i as u32);
            let mod_path = self.mod_path(adt.module);
            let kind = match adt.kind {
                AdtKind::Enum => SymbolKind::Enum,
                AdtKind::Record => SymbolKind::Struct,
            };
            let bare = bare_name(&adt.name).to_owned();
            let id = SymbolId {
                module_path: mod_path.clone(),
                kind,
                qualified_name: bare.clone(),
                disambiguator: 0,
            };
            let sel = self.decl_span(adt.span);
            let generics_str = format_generic_names(&adt.generics);
            let label = format!("{} {bare}{generics_str}", adt_kind_kw(adt.kind));
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: bare.clone(),
                    location: SymbolLocation {
                        file: adt.span.file,
                        full_span: adt.span,
                        selection_span: sel,
                    },
                    label: label.clone(),
                    ty: format!("{bare}{generics_str}"),
                    container: self.mod_container(adt.module),
                    mutable: false,
                },
                true,
            );
            self.adt_symbols.push(id);

            let adt_container = format!("{} {bare}", adt_kind_kw(adt.kind));
            for (vi, variant) in adt.variants.iter().enumerate() {
                if adt.kind == AdtKind::Enum {
                    let vspan = self
                        .variant_ast_spans
                        .get(&(adt_ref, vi as u32))
                        .copied()
                        .unwrap_or(adt.span);
                    let vsel = self.decl_span(vspan);
                    let vid = SymbolId {
                        module_path: mod_path.clone(),
                        kind: SymbolKind::EnumVariant,
                        qualified_name: format!("{bare}::{}", variant.name),
                        disambiguator: 0,
                    };
                    let vlabel = format!("{bare}.{}", variant.name);
                    self.register_symbol(
                        SymbolRecord {
                            id: vid.clone(),
                            name: variant.name.clone(),
                            location: SymbolLocation {
                                file: vspan.file,
                                full_span: vspan,
                                selection_span: vsel,
                            },
                            label: vlabel,
                            ty: format!("{bare}{generics_str}"),
                            container: Some(adt_container.clone()),
                            mutable: false,
                        },
                        true,
                    );
                    self.variant_symbols.insert((adt_ref, vi as u32), vid);
                }

                let user_fields = adt.user_field_count(vi as u32);
                for (fi, field) in variant.fields.iter().take(user_fields).enumerate() {
                    let fspan = self
                        .field_ast_spans
                        .get(&(adt_ref, vi as u32, fi as u32))
                        .copied()
                        .unwrap_or(adt.span);
                    let fsel = self.decl_span(fspan);
                    let qname = if adt.kind == AdtKind::Enum {
                        format!("{bare}::{}.{}", variant.name, field.name)
                    } else {
                        format!("{bare}.{}", field.name)
                    };
                    let fid = SymbolId {
                        module_path: mod_path.clone(),
                        kind: SymbolKind::Field,
                        qualified_name: qname,
                        disambiguator: 0,
                    };
                    let fty = format_ty(self.items, self.types, field.ty, &adt.generic_bounds);
                    self.register_symbol(
                        SymbolRecord {
                            id: fid.clone(),
                            name: field.name.clone(),
                            location: SymbolLocation {
                                file: fspan.file,
                                full_span: fspan,
                                selection_span: fsel,
                            },
                            label: format!("{}: {fty}", field.name),
                            ty: fty,
                            container: Some(adt_container.clone()),
                            mutable: false,
                        },
                        true,
                    );
                    self.field_symbols
                        .insert((adt_ref, vi as u32, fi as u32), fid);
                }
            }
        }

        // 4. Traits & Trait Methods
        for (i, tr) in self.items.traits.iter().enumerate() {
            let tr_ref = TraitRef(i as u32);
            let mod_path = self.mod_path(tr.module);
            let bare = bare_name(&tr.name).to_owned();
            let id = SymbolId {
                module_path: mod_path.clone(),
                kind: SymbolKind::Trait,
                qualified_name: bare.clone(),
                disambiguator: 0,
            };
            let sel = self.decl_span(tr.span);
            let label = format!("trait {bare}");
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: bare.clone(),
                    location: SymbolLocation {
                        file: tr.span.file,
                        full_span: tr.span,
                        selection_span: sel,
                    },
                    label: label.clone(),
                    ty: label,
                    container: self.mod_container(tr.module),
                    mutable: false,
                },
                true,
            );
            self.trait_symbols.push(id);

            for m in &tr.methods {
                let mspan = self
                    .trait_method_ast_spans
                    .get(&(tr_ref, m.name.clone()))
                    .copied()
                    .or_else(|| m.default_ast.map(|a| a.span))
                    .unwrap_or(tr.span);
                let msel = self.decl_span(mspan);
                let mid = SymbolId {
                    module_path: mod_path.clone(),
                    kind: SymbolKind::Method,
                    qualified_name: format!("{bare}::{}", m.name),
                    disambiguator: 0,
                };
                let params_str: Vec<String> = m
                    .params
                    .iter()
                    .map(|p| format_ty(self.items, self.types, *p, &m.generics))
                    .collect();
                let res_str = format_ty(self.items, self.types, m.result, &m.generics);
                let sig = format!("fn {}({}) -> {res_str}", m.name, params_str.join(", "));
                let fn_ty = format!("fn({}) -> {res_str}", params_str.join(", "));
                self.register_symbol(
                    SymbolRecord {
                        id: mid.clone(),
                        name: m.name.clone(),
                        location: SymbolLocation {
                            file: mspan.file,
                            full_span: mspan,
                            selection_span: msel,
                        },
                        label: sig,
                        ty: fn_ty,
                        container: Some(format!("trait {bare}")),
                        mutable: false,
                    },
                    true,
                );
                self.trait_method_symbols
                    .insert((tr_ref, m.name.clone()), mid);
            }
        }

        // 5. Functions & Methods
        for (i, fdecl) in self.items.fns.iter().enumerate() {
            let fref = FnRef(i as u32);
            let mod_path = self.mod_path(fdecl.module);
            let container = self
                .fn_containers
                .get(&fref)
                .cloned()
                .or_else(|| self.mod_container(fdecl.module));
            let is_method = self.fn_containers.contains_key(&fref);
            let bare = fdecl.ast.name.clone();
            let qname = if is_method {
                format!(
                    "{}::{bare}",
                    self.fn_containers
                        .get(&fref)
                        .map(|s| s.as_str())
                        .unwrap_or("")
                )
            } else {
                bare.clone()
            };
            let id = self.next_top_symbol_id(
                mod_path,
                if is_method {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
                qname,
            );
            let sel = self.decl_span(fdecl.ast.span);
            let sig = format_fn_signature(self.items, self.types, fdecl, None);
            let fn_ty = format_fn_type(self.items, self.types, fdecl, None);
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: bare,
                    location: SymbolLocation {
                        file: fdecl.ast.span.file,
                        full_span: fdecl.ast.span,
                        selection_span: sel,
                    },
                    label: sig,
                    ty: fn_ty,
                    container,
                    mutable: false,
                },
                true,
            );
            self.fn_symbols.push(id);
        }

        // Link every `impl Trait for T` method to its canonical `trait Trait` method so
        // semantic references and safe rename treat them as a single equivalence group.
        for ti in &self.items.trait_impls {
            for (method_name, fref) in &ti.methods {
                if let Some(impl_sym) = self.fn_symbols.get(fref.0 as usize).cloned()
                    && let Some(trait_sym) = self
                        .trait_method_symbols
                        .get(&(ti.trait_ref, method_name.clone()))
                        .cloned()
                {
                    self.index.trait_method_links.insert(impl_sym, trait_sym);
                }
            }
        }

        // 6. Foreign functions
        for fgn in &self.items.foreigns {
            let bare = bare_name(&fgn.name).to_owned();
            let id = self.next_top_symbol_id(
                String::new(),
                SymbolKind::ForeignFunction,
                fgn.name.clone(),
            );
            let sel = self.decl_span(fgn.span);
            let pstrs: Vec<String> = fgn
                .params
                .iter()
                .map(|p| format_ty(self.items, self.types, *p, &[]))
                .collect();
            let rstr = format_ty(self.items, self.types, fgn.result, &[]);
            let label = format!("extern fn {bare}({}) -> {rstr}", pstrs.join(", "));
            let ty = format!("fn({}) -> {rstr}", pstrs.join(", "));
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: bare,
                    location: SymbolLocation {
                        file: fgn.span.file,
                        full_span: fgn.span,
                        selection_span: sel,
                    },
                    label,
                    ty,
                    container: None,
                    mutable: false,
                },
                true,
            );
            self.foreign_symbols.push(id);
        }

        // 7. Consts & Type aliases (from AST items so spans are exact)
        for c in &self.items.consts {
            let mod_path = self.mod_path(c.module);
            let bare = bare_name(&c.name).to_owned();
            let span = self
                .find_const_span(c.module, &bare)
                .unwrap_or_else(|| Span::new(self.mod_file_ids[c.module.0 as usize], 0, 0));
            let sel = self.decl_span(span);
            let ty_str =
                c.ty.map(|t| format_ty(self.items, self.types, t, &[]))
                    .unwrap_or_else(|| "<unknown>".to_owned());
            let id = self.next_top_symbol_id(mod_path, SymbolKind::Const, bare.clone());
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: bare.clone(),
                    location: SymbolLocation {
                        file: span.file,
                        full_span: span,
                        selection_span: sel,
                    },
                    label: format!("const {bare}: {ty_str}"),
                    ty: ty_str,
                    container: self.mod_container(c.module),
                    mutable: false,
                },
                true,
            );
            self.const_symbols.push(id);
        }

        for (mod_idx, m) in self.modules.iter().enumerate() {
            let midx = ModIdx(mod_idx as u32);
            let mod_path = self.mod_path(midx);
            let mut alias_ord = 0u32;
            for item in &m.ast.items {
                if let ast::ItemKind::TypeAlias(ta) = &item.kind {
                    let target_ty = self
                        .items
                        .modules
                        .get(mod_idx)
                        .and_then(|ms| ms.type_aliases.get(alias_ord as usize))
                        .map(|(_, t)| format_ty(self.items, self.types, *t, &[]))
                        .unwrap_or_else(|| ta.name.clone());
                    let id = self.next_top_symbol_id(
                        mod_path.clone(),
                        SymbolKind::TypeAlias,
                        ta.name.clone(),
                    );
                    let sel = self.decl_span(item.span);
                    self.register_symbol(
                        SymbolRecord {
                            id: id.clone(),
                            name: ta.name.clone(),
                            location: SymbolLocation {
                                file: item.span.file,
                                full_span: item.span,
                                selection_span: sel,
                            },
                            label: format!("type {} = {target_ty}", ta.name),
                            ty: target_ty,
                            container: self.mod_container(midx),
                            mutable: false,
                        },
                        true,
                    );
                    self.type_alias_symbols.insert((midx, alias_ord), id);
                    alias_ord += 1;
                }
            }
        }

        Ok(())
    }

    fn find_const_span(&self, module: ModIdx, bare: &str) -> Option<Span> {
        let m = self.modules.get(module.0 as usize)?;
        for item in &m.ast.items {
            if let ast::ItemKind::Const(c) = &item.kind
                && c.name == bare
            {
                return Some(item.span);
            }
        }
        None
    }

    /// Indexes module-level AST items (imports, structs, enums, traits, impl headers,
    /// type aliases, consts, externs) WITHOUT walking function/method bodies.
    fn collect_top_references(
        &mut self,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), Vec<Diagnostic>> {
        for (mod_idx, m) in self.modules.iter().enumerate() {
            check_cancel(cancel)?;
            let midx = ModIdx(mod_idx as u32);
            let mut impl_ord = 0usize;
            for item in &m.ast.items {
                self.index_top_ast_item(midx, item, &mut impl_ord);
            }
        }
        Ok(())
    }

    /// Populates per-function [`FnSemanticFragment`]s in O(dirty functions):
    /// unchanged functions reuse their `Arc<FnSemanticFragment>` directly (zero
    /// AST/THIR traversal), while freshly inferred functions build new fragments.
    fn collect_fn_fragments(
        &mut self,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), Vec<Diagnostic>> {
        let fn_count = self.items.fns.len();
        for i in 0..fn_count {
            check_cancel(cancel)?;
            let fdecl = &self.items.fns[i];
            let frag_key = self.fn_keys[i]
                .clone()
                .unwrap_or_else(|| format!("{}#dup{i}", fdecl.name));
            if let Some(reused) = self.reused_frags[i].take() {
                self.index.reused_fn_fragments += 1;
                self.index
                    .fn_fragments_by_file
                    .entry(reused.file_id)
                    .or_default()
                    .push(Arc::clone(&reused));
                self.index.fn_fragments.insert(frag_key, reused);
                continue;
            }

            let mut frag = FnSemanticFragment::new(
                fdecl.ast.span.file,
                fdecl.ast.span,
                self.fn_ast_fps[i],
                self.fn_text_fps[i],
                self.item_table_fp,
                self.fn_had_error[i],
            );
            frag.completion.module_path = self.mod_path(fdecl.module);
            frag.completion.body_span = match &fdecl.ast.body {
                ast::FunctionBody::Block(b) => b.span,
                ast::FunctionBody::Expression(e) => e.span,
                ast::FunctionBody::Declaration => fdecl.ast.span,
            };
            if let Some((edges, complete)) = self.fresh_budget_edges[i].take() {
                frag.instance_deps = edges;
                frag.budget_deps_complete = complete;
            }
            self.active_frag = Some(frag);
            self.active_expr_tys.clear();
            self.active_adt_record_spans.clear();
            self.active_pat_adt_spans.clear();
            self.active_local_ty_scopes.clear();
            self.active_scope_depth = 0;
            self.active_closure_stack.clear();

            let mut gmap = self
                .fn_parent_gmap
                .get(&fdecl.ast.span)
                .cloned()
                .unwrap_or_default();
            let extra =
                self.register_generic_params(fdecl.module, &fdecl.name, &fdecl.ast.generics, true);
            gmap.extend(extra);
            self.record_fn_generic_completions(fdecl, &gmap);
            self.index_fn_ast_types(fdecl.module, fdecl.ast, &gmap);

            if let Some(thir) = self.thir_fns.get(i).and_then(|o| o.as_deref()) {
                let fref = FnRef(i as u32);
                self.index_thir_function(fref, fdecl, thir);
            }
            if let Some(receivers) = self.fn_receivers.get(i) {
                for (&sp, &ty) in receivers {
                    if !is_empty_span(sp) && !ty_contains_error(self.types, ty) {
                        self.active_expr_tys.insert(sp, ty);
                    }
                }
            }
            self.index_fn_post_thir_refs(fdecl, &gmap);
            self.collect_fn_ast_member_sites(fdecl);
            if let Some(active) = self.active_frag.as_mut() {
                dedup_local_bindings(&mut active.completion.local_bindings);
            }

            frag = self.active_frag.take().expect("active_frag set above");
            frag.finalize();
            let arc = Arc::new(frag);
            self.index.rebuilt_fn_fragments += 1;
            self.index
                .fn_fragments_by_file
                .entry(arc.file_id)
                .or_default()
                .push(Arc::clone(&arc));
            self.index.fn_fragments.insert(frag_key, arc);
        }
        Ok(())
    }

    fn index_top_ast_item(&mut self, midx: ModIdx, item: &ast::Item, impl_ord: &mut usize) {
        match &item.kind {
            ast::ItemKind::Import(imp) => {
                let alias = imp
                    .alias
                    .as_deref()
                    .or_else(|| imp.path.last().map(String::as_str))
                    .unwrap_or("");
                let target_mod = self
                    .items
                    .modules
                    .get(midx.0 as usize)
                    .and_then(|ms| ms.imports.get(alias).copied())
                    .or_else(|| {
                        let joined = imp.path.join(".");
                        self.items.mod_by_path.get(&joined).copied()
                    });
                if let Some(target_midx) = target_mod
                    && let Some(target_sym) = self.mod_symbols.get(target_midx.0 as usize).cloned()
                {
                    let target_name = self.mod_path(target_midx);
                    let display = if target_name.is_empty() {
                        "main".to_owned()
                    } else {
                        target_name
                    };
                    let (seg_spans, alias_span) = self
                        .name_spans(item.span.file)
                        .and_then(|ns| ns.import_spans.get(&item.span))
                        .map(|(s, a)| (s.as_slice(), *a))
                        .unwrap_or((&[], None));
                    let origin = seg_spans.last().copied().unwrap_or(item.span);
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: target_sym.clone(),
                        ty: format!("module {display}"),
                        signature: Some(format!("module {display}")),
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                    if let (Some(alias_name), Some(alias_span)) = (&imp.alias, alias_span)
                        && alias_span != origin
                    {
                        let mod_path = self.mod_path(midx);
                        let alias_id = self.next_top_symbol_id(
                            mod_path,
                            SymbolKind::Import,
                            alias_name.clone(),
                        );
                        self.register_symbol(
                            SymbolRecord {
                                id: alias_id.clone(),
                                name: alias_name.clone(),
                                location: SymbolLocation {
                                    file: alias_span.file,
                                    full_span: item.span,
                                    selection_span: alias_span,
                                },
                                label: format!("import {display} as {alias_name}"),
                                ty: format!("module {display}"),
                                container: self.mod_container(midx),
                                mutable: false,
                            },
                            true,
                        );
                        self.import_alias_symbols
                            .insert((midx, alias_name.clone()), alias_id.clone());
                        self.index.import_alias_targets.insert(alias_id, target_sym);
                    }
                }
            }
            ast::ItemKind::Function(_) => {
                // Indexed per-function inside `collect_fn_fragments`.
            }
            ast::ItemKind::Aggregate(agg) => {
                let gmap = self.register_generic_params(midx, &agg.name, &agg.generics, false);
                self.index_generic_param_bounds(midx, &agg.generics, &gmap);
                for field in &agg.fields {
                    self.index_type_ref(midx, &field.ty, &gmap);
                }
                self.index_scope_refs_in_span(item.span, &gmap, None);
                if !gmap.is_empty() {
                    for method_item in &agg.methods {
                        if let ast::ItemKind::Function(mf) = &method_item.kind {
                            self.fn_parent_gmap.insert(mf.span, gmap.clone());
                        }
                    }
                }
            }
            ast::ItemKind::Enum(en) => {
                let gmap = self.register_generic_params(midx, &en.name, &en.generics, false);
                self.index_generic_param_bounds(midx, &en.generics, &gmap);
                for v in &en.variants {
                    match &v.fields {
                        ast::VariantFields::Unit => {}
                        ast::VariantFields::Tuple(tf) => {
                            for f in tf {
                                self.index_type_ref(midx, &f.ty, &gmap);
                            }
                        }
                        ast::VariantFields::Record(rf) => {
                            for f in rf {
                                self.index_type_ref(midx, &f.ty, &gmap);
                            }
                        }
                    }
                }
                self.index_scope_refs_in_span(item.span, &gmap, None);
            }
            ast::ItemKind::Trait(tr) => {
                let gmap = self.register_generic_params(midx, &tr.name, &tr.generics, false);
                self.index_generic_param_bounds(midx, &tr.generics, &gmap);
                for b in &tr.bounds {
                    self.index_type_ref(midx, b, &gmap);
                }
                self.index_scope_refs_in_span(item.span, &gmap, None);
                for member in &tr.members {
                    if let ast::ItemKind::Function(mf) = &member.kind {
                        let mut mgmap = gmap.clone();
                        let extra = self.register_generic_params(
                            midx,
                            &format!("{}::{}", tr.name, mf.name),
                            &mf.generics,
                            false,
                        );
                        mgmap.extend(extra);
                        self.index_fn_ast_types(midx, mf, &mgmap);
                        self.index_scope_refs_in_span(mf.span, &mgmap, None);
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                let owner = format!("impl#{impl_ord}");
                *impl_ord += 1;
                let gmap = self.register_generic_params(midx, &owner, &imp.generics, false);
                self.index_generic_param_bounds(midx, &imp.generics, &gmap);
                if let Some(tr_ty) = &imp.trait_type {
                    self.index_type_ref(midx, tr_ty, &gmap);
                }
                self.index_type_ref(midx, &imp.target, &gmap);
                for wc in &imp.where_clause {
                    if let ast::BoundSubject::Type(t) = &wc.subject {
                        self.index_type_ref(midx, t, &gmap);
                    }
                    for b in &wc.bounds {
                        self.index_type_ref(midx, b, &gmap);
                    }
                }
                self.index_scope_refs_in_span(item.span, &gmap, None);
                if !gmap.is_empty() {
                    for member in &imp.members {
                        if let ast::ItemKind::Function(mf) = &member.kind {
                            self.fn_parent_gmap.insert(mf.span, gmap.clone());
                        }
                    }
                }
            }
            ast::ItemKind::TypeAlias(ta) => {
                let gmap = self.register_generic_params(midx, &ta.name, &ta.generics, false);
                self.index_generic_param_bounds(midx, &ta.generics, &gmap);
                for b in &ta.bounds {
                    self.index_type_ref(midx, b, &gmap);
                }
                if let Some(v) = &ta.value {
                    self.index_type_ref(midx, v, &gmap);
                }
                self.index_scope_refs_in_span(item.span, &gmap, None);
            }
            ast::ItemKind::Const(c) => {
                let empty = HashMap::new();
                if let Some(t) = &c.ty {
                    self.index_type_ref(midx, t, &empty);
                }
            }
            ast::ItemKind::Extern { function, .. } => {
                let empty = HashMap::new();
                self.index_fn_ast_types(midx, function, &empty);
            }
            ast::ItemKind::Meta(_) => {}
        }
    }

    fn register_generic_params(
        &mut self,
        midx: ModIdx,
        owner: &str,
        generics: &[ast::GenericParam],
        in_fragment: bool,
    ) -> HashMap<String, SymbolId> {
        let mod_path = self.mod_path(midx);
        let owner_hash = fnv1a_32(owner) as u64;
        let mut out = HashMap::new();
        for (gi, g) in generics.iter().enumerate() {
            let qname = format!("{owner}::{}", g.name);
            let id = if in_fragment {
                SymbolId {
                    module_path: mod_path.clone(),
                    kind: SymbolKind::GenericParam,
                    qualified_name: qname,
                    disambiguator: (owner_hash << 32) | ((gi as u64) + 1),
                }
            } else {
                self.next_top_symbol_id(mod_path.clone(), SymbolKind::GenericParam, qname)
            };
            let sel = self.decl_span(g.span);
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: g.name.clone(),
                    location: SymbolLocation {
                        file: g.span.file,
                        full_span: g.span,
                        selection_span: sel,
                    },
                    label: format!("type param {}", g.name),
                    ty: g.name.clone(),
                    container: Some(owner.to_owned()),
                    mutable: false,
                },
                true,
            );
            out.insert(g.name.clone(), id);
        }
        out
    }

    fn index_generic_param_bounds(
        &mut self,
        midx: ModIdx,
        generics: &[ast::GenericParam],
        gmap: &HashMap<String, SymbolId>,
    ) {
        for g in generics {
            match &g.kind {
                ast::GenericParamKind::Type(bounds) => {
                    for b in bounds {
                        self.index_type_ref(midx, b, gmap);
                    }
                }
                ast::GenericParamKind::Const(ty) => {
                    self.index_type_ref(midx, ty, gmap);
                }
                ast::GenericParamKind::Scope => {}
            }
        }
    }

    fn index_fn_ast_types(
        &mut self,
        midx: ModIdx,
        f: &ast::Function,
        gmap: &HashMap<String, SymbolId>,
    ) {
        self.index_generic_param_bounds(midx, &f.generics, gmap);
        for p in &f.params {
            self.index_type_ref(midx, &p.ty, gmap);
        }
        if let Some(ret) = &f.return_type {
            self.index_type_ref(midx, ret, gmap);
        }
        for wc in &f.where_clause {
            if let ast::BoundSubject::Type(t) = &wc.subject {
                self.index_type_ref(midx, t, gmap);
            }
            for b in &wc.bounds {
                self.index_type_ref(midx, b, gmap);
            }
        }
        match &f.body {
            ast::FunctionBody::Block(b) => self.index_block_ast_types(midx, b, gmap),
            ast::FunctionBody::Expression(e) => self.index_expr_ast_types(midx, e, gmap),
            ast::FunctionBody::Declaration => {}
        }
    }

    fn index_block_ast_types(
        &mut self,
        midx: ModIdx,
        block: &ast::Block,
        gmap: &HashMap<String, SymbolId>,
    ) {
        for stmt in &block.statements {
            match &stmt.kind {
                ast::StmtKind::Binding { ty, value, .. } => {
                    if let Some(t) = ty {
                        self.index_type_ref(midx, t, gmap);
                    }
                    self.index_expr_ast_types(midx, value, gmap);
                }
                ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => {
                    self.index_expr_ast_types(midx, e, gmap);
                }
                ast::StmtKind::Defer(b) => self.index_block_ast_types(midx, b, gmap),
                ast::StmtKind::Assign { target, value, .. }
                | ast::StmtKind::CoalesceAssign { target, value }
                | ast::StmtKind::XorAssign { target, value } => {
                    self.index_expr_ast_types(midx, target, gmap);
                    self.index_expr_ast_types(midx, value, gmap);
                }
                ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
            }
        }
        if let Some(tail) = &block.tail {
            self.index_expr_ast_types(midx, tail, gmap);
        }
    }

    fn index_expr_ast_types(
        &mut self,
        midx: ModIdx,
        expr: &ast::Expr,
        gmap: &HashMap<String, SymbolId>,
    ) {
        match &expr.kind {
            ast::ExprKind::Block { block: b, .. }
            | ast::ExprKind::Unsafe(b)
            | ast::ExprKind::SyncBlock { block: b }
            | ast::ExprKind::SerialBlock { body: b, .. }
            | ast::ExprKind::Merge { body: b, .. }
            | ast::ExprKind::Loop { body: b, .. }
            | ast::ExprKind::MetaBlock { block: b, .. } => {
                self.index_block_ast_types(midx, b, gmap);
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                        self.index_expr_ast_types(midx, e, gmap);
                    }
                }
                self.index_block_ast_types(midx, then_body, gmap);
                if let Some(eb) = else_body {
                    self.index_expr_ast_types(midx, eb, gmap);
                }
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                        self.index_expr_ast_types(midx, e, gmap);
                    }
                }
                self.index_block_ast_types(midx, body, gmap);
            }
            ast::ExprKind::For { iterable, body, .. } => {
                self.index_expr_ast_types(midx, iterable, gmap);
                self.index_block_ast_types(midx, body, gmap);
            }
            ast::ExprKind::Match { value, arms } => {
                self.index_expr_ast_types(midx, value, gmap);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.index_expr_ast_types(midx, g, gmap);
                    }
                    self.index_expr_ast_types(midx, &arm.body, gmap);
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
                        self.index_type_ref(midx, t, gmap);
                    }
                }
                if let Some(rt) = return_type {
                    self.index_type_ref(midx, rt, gmap);
                }
                self.index_expr_ast_types(midx, body, gmap);
            }
            ast::ExprKind::Ascribed { ty, value } => {
                self.index_type_ref(midx, ty, gmap);
                self.index_expr_ast_types(midx, value, gmap);
            }
            ast::ExprKind::TypeApply { callee, arguments } => {
                self.index_expr_ast_types(midx, callee, gmap);
                for arg in arguments {
                    match arg {
                        ast::GenericArg::Type(t) => self.index_type_ref(midx, t, gmap),
                        ast::GenericArg::Scope(_)
                        | ast::GenericArg::Const(_)
                        | ast::GenericArg::AssociatedBinding(_) => {}
                    }
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.index_expr_ast_types(midx, callee, gmap);
                for a in arguments {
                    self.index_expr_ast_types(midx, &a.value, gmap);
                }
            }
            ast::ExprKind::Record { ty, base, fields } => {
                if let Some(t_expr) = ty {
                    self.index_expr_ast_types(midx, t_expr, gmap);
                    let mut path = Vec::new();
                    extract_expr_path(t_expr, &mut path);
                    if !path.is_empty()
                        && let Some(adt_ref) = self.items.resolve_adt_of(midx, &path, self.types)
                    {
                        let adt = self.items.adt(adt_ref);
                        if let Some(v0) = adt.variants.first() {
                            for f in fields {
                                if let Some((fi, fdecl)) = v0
                                    .fields
                                    .iter()
                                    .enumerate()
                                    .find(|(_, fd)| fd.name == f.name)
                                    && let Some(sym_id) =
                                        self.field_symbols.get(&(adt_ref, 0, fi as u32)).cloned()
                                {
                                    let fspan = self.decl_span(f.span);
                                    let fty = format_ty(
                                        self.items,
                                        self.types,
                                        fdecl.ty,
                                        &adt.generic_bounds,
                                    );
                                    let ref_kind = if self.is_shorthand_pun(fspan) {
                                        ReferenceKind::ShorthandFieldPun
                                    } else {
                                        ReferenceKind::Normal
                                    };
                                    self.add_ref(ReferenceEntry {
                                        origin_span: fspan,
                                        target: sym_id,
                                        ty: fty,
                                        signature: None,
                                        instantiation: None,
                                        is_error: false,
                                        ref_kind,
                                    });
                                }
                            }
                        }
                    }
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.index_expr_ast_types(midx, v, gmap);
                    }
                }
                if let Some(b) = base {
                    self.index_expr_ast_types(midx, b, gmap);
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
                self.index_expr_ast_types(midx, left, gmap);
                self.index_expr_ast_types(midx, right, gmap);
            }
            ast::ExprKind::Not { expr: operand }
            | ast::ExprKind::Neg { expr: operand }
            | ast::ExprKind::Borrow { expr: operand, .. }
            | ast::ExprKind::AddrOf { expr: operand, .. }
            | ast::ExprKind::Deref { expr: operand }
            | ast::ExprKind::Place { expr: operand, .. }
            | ast::ExprKind::Propagate { expr: operand }
            | ast::ExprKind::NumericCast { expr: operand, .. }
            | ast::ExprKind::Member {
                object: operand, ..
            }
            | ast::ExprKind::Group(operand)
            | ast::ExprKind::MetaEval(operand)
            | ast::ExprKind::MetaSplice(operand) => {
                self.index_expr_ast_types(midx, operand, gmap);
            }
            ast::ExprKind::OptionalChain {
                expr: base,
                postfix,
            } => {
                self.index_expr_ast_types(midx, base, gmap);
                for step in postfix {
                    match step {
                        ast::ChainStep::Index { index, .. } => {
                            self.index_expr_ast_types(midx, index, gmap);
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.index_expr_ast_types(midx, s, gmap);
                            }
                            if let Some(e) = end {
                                self.index_expr_ast_types(midx, e, gmap);
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.index_expr_ast_types(midx, &a.value, gmap);
                            }
                        }
                        ast::ChainStep::TypeApply { arguments, .. } => {
                            for arg in arguments {
                                if let ast::GenericArg::Type(t) = arg {
                                    self.index_type_ref(midx, t, gmap);
                                }
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::NumericCast { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {}
                    }
                }
            }
            ast::ExprKind::Go { body, .. } => match body {
                ast::GoBody::Expr(e) => self.index_expr_ast_types(midx, e, gmap),
                ast::GoBody::Block(b) => self.index_block_ast_types(midx, b, gmap),
            },
            ast::ExprKind::Tuple(elems) | ast::ExprKind::Array(elems) => {
                for e in elems {
                    self.index_expr_ast_types(midx, e, gmap);
                }
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                self.index_expr_ast_types(midx, value, gmap);
                self.index_expr_ast_types(midx, length, gmap);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                self.index_expr_ast_types(midx, object, gmap);
                if let Some(s) = start {
                    self.index_expr_ast_types(midx, s, gmap);
                }
                if let Some(e) = end {
                    self.index_expr_ast_types(midx, e, gmap);
                }
            }
            ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
                if let Some(e) = opt {
                    self.index_expr_ast_types(midx, e, gmap);
                }
            }
            ast::ExprKind::Select { arms } => {
                for arm in arms {
                    self.index_expr_ast_types(midx, &arm.candidate, gmap);
                    self.index_expr_ast_types(midx, &arm.handler, gmap);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    fn resolve_module_qualifier_symbol(
        &self,
        midx: ModIdx,
        ident: &str,
    ) -> Option<(SymbolId, String)> {
        if let Some(alias_sym) = self.import_alias_symbols.get(&(midx, ident.to_owned())) {
            let mname = self
                .index
                .import_alias_targets
                .get(alias_sym)
                .map(|m| m.qualified_name.clone())
                .unwrap_or_else(|| ident.to_owned());
            return Some((alias_sym.clone(), mname));
        }
        let target_mod = self
            .items
            .modules
            .get(midx.0 as usize)
            .and_then(|ms| ms.imports.get(ident).copied())?;
        let msym = self.mod_symbols.get(target_mod.0 as usize).cloned()?;
        Some((msym, self.mod_path(target_mod)))
    }

    fn index_type_ref(
        &mut self,
        midx: ModIdx,
        ty_ref: &ast::TypeRef,
        gmap: &HashMap<String, SymbolId>,
    ) {
        match &ty_ref.kind {
            ast::TypeKind::Named { path, args } => {
                for arg in args {
                    match arg {
                        ast::GenericArg::Type(t) => self.index_type_ref(midx, t, gmap),
                        ast::GenericArg::Scope(_)
                        | ast::GenericArg::Const(_)
                        | ast::GenericArg::AssociatedBinding(_) => {}
                    }
                }
                let seg_spans = self
                    .name_spans(ty_ref.span.file)
                    .and_then(|ns| ns.type_path_spans.get(&ty_ref.span))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if path.len() == 1 {
                    let name = &path[0];
                    if let Some(gid) = gmap.get(name).cloned() {
                        let span = seg_spans.first().copied().unwrap_or(ty_ref.span);
                        self.add_ref(ReferenceEntry {
                            origin_span: span,
                            target: gid,
                            ty: name.clone(),
                            signature: None,
                            instantiation: None,
                            is_error: false,
                            ref_kind: ReferenceKind::Normal,
                        });
                        return;
                    }
                } else if path.len() >= 2 {
                    // Record module qualifier / import alias reference (`model` in `model.Point`).
                    if let Some((msym, mname)) =
                        self.resolve_module_qualifier_symbol(midx, &path[0])
                    {
                        let mspan = seg_spans.first().copied().unwrap_or(ty_ref.span);
                        self.add_ref(ReferenceEntry {
                            origin_span: mspan,
                            target: msym,
                            ty: format!("module {mname}"),
                            signature: Some(format!("module {mname}")),
                            instantiation: None,
                            is_error: false,
                            ref_kind: ReferenceKind::Normal,
                        });
                    }
                }

                if let Some(item_ref) = self.items.lookup_item(midx, path)
                    && let Some(target_sym) = self.symbol_for_item_ref(item_ref)
                {
                    let last = path.last().map(String::as_str).unwrap_or("");
                    let span = seg_spans.last().copied().unwrap_or(ty_ref.span);
                    let ty_str = self
                        .lookup_symbol(&target_sym)
                        .map(|s| s.ty.clone())
                        .unwrap_or_else(|| last.to_owned());
                    self.add_ref(ReferenceEntry {
                        origin_span: span,
                        target: target_sym,
                        ty: ty_str,
                        signature: None,
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ast::TypeKind::Ref { ty, .. }
            | ast::TypeKind::ScopePtr { ty, .. }
            | ast::TypeKind::RawPtr { ty, .. }
            | ast::TypeKind::Group(ty)
            | ast::TypeKind::Optional { ty }
            | ast::TypeKind::ForScope { ty, .. }
            | ast::TypeKind::Relaxed(ty) => self.index_type_ref(midx, ty, gmap),
            ast::TypeKind::Array { element, .. } => self.index_type_ref(midx, element, gmap),
            ast::TypeKind::Tuple(elems)
            | ast::TypeKind::Union(elems)
            | ast::TypeKind::AnonymousBound(elems) => {
                for e in elems {
                    self.index_type_ref(midx, e, gmap);
                }
            }
            ast::TypeKind::Function { params, result, .. }
            | ast::TypeKind::ForeignFunction { params, result, .. }
            | ast::TypeKind::Callable { params, result, .. } => {
                for p in params {
                    self.index_type_ref(midx, p, gmap);
                }
                self.index_type_ref(midx, result, gmap);
            }
            ast::TypeKind::ErrorUnion { ok, err } => {
                self.index_type_ref(midx, ok, gmap);
                self.index_type_ref(midx, err, gmap);
            }
            ast::TypeKind::Dyn { path, args, .. } => {
                for arg in args {
                    if let ast::GenericArg::Type(t) = arg {
                        self.index_type_ref(midx, t, gmap);
                    }
                }
                let seg_spans = self
                    .name_spans(ty_ref.span.file)
                    .and_then(|ns| ns.type_path_spans.get(&ty_ref.span))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if path.len() >= 2
                    && let Some((msym, mname)) =
                        self.resolve_module_qualifier_symbol(midx, &path[0])
                {
                    let mspan = seg_spans.first().copied().unwrap_or(ty_ref.span);
                    self.add_ref(ReferenceEntry {
                        origin_span: mspan,
                        target: msym,
                        ty: format!("module {mname}"),
                        signature: Some(format!("module {mname}")),
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
                if let Some(item_ref) = self.items.lookup_item(midx, path)
                    && let Some(target_sym) = self.symbol_for_item_ref(item_ref)
                {
                    let last = path.last().map(String::as_str).unwrap_or("");
                    let span = seg_spans.last().copied().unwrap_or(ty_ref.span);
                    self.add_ref(ReferenceEntry {
                        origin_span: span,
                        target: target_sym,
                        ty: format!("dyn {last}"),
                        signature: None,
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ast::TypeKind::Wildcard
            | ast::TypeKind::MetaEval(_)
            | ast::TypeKind::MetaSplice(_)
            | ast::TypeKind::MetaBlock(_) => {}
        }
    }

    fn symbol_for_item_ref(&self, item_ref: ItemRef) -> Option<SymbolId> {
        match item_ref {
            ItemRef::Fn(f) => self.fn_symbols.get(f.0 as usize).cloned(),
            ItemRef::Adt(a) => self.adt_symbols.get(a.0 as usize).cloned(),
            ItemRef::Foreign(f) => self.foreign_symbols.get(f.0 as usize).cloned(),
            ItemRef::Trait(t) => self.trait_symbols.get(t.0 as usize).cloned(),
            ItemRef::TypeAlias(m, idx) => self.type_alias_symbols.get(&(m, idx)).cloned(),
            ItemRef::Const(c) => self.const_symbols.get(c.0 as usize).cloned(),
        }
    }

    fn index_thir_function(&mut self, fref: FnRef, fdecl: &FnDecl<'a>, thir: &ThirFn) {
        let mod_path = self.mod_path(fdecl.module);
        let fn_owner = format!("fn {}", fdecl.name);
        let fn_hash = fnv1a_32(&fdecl.name) as u64;

        // Register parameters & locals with unique disambiguators so shadowed bindings
        // in nested blocks always have distinct SymbolIds and distinct types.
        let mut local_symbols: Vec<Option<SymbolId>> = Vec::with_capacity(thir.locals.len());
        let param_set: HashMap<LocalId, usize> = thir
            .params
            .iter()
            .enumerate()
            .map(|(idx, lid)| (*lid, idx))
            .collect();

        for (i, info) in thir.locals.iter().enumerate() {
            let lid = LocalId(i as u32);
            if info.name.is_empty() || info.name.starts_with('\0') || is_empty_span(info.span) {
                local_symbols.push(None);
                continue;
            }
            let is_param = param_set.contains_key(&lid);
            let ty_str = format_ty(self.items, self.types, info.ty, &fdecl.generics);
            let id = SymbolId {
                module_path: mod_path.clone(),
                kind: if is_param {
                    SymbolKind::Param
                } else {
                    SymbolKind::Local
                },
                qualified_name: format!("{}::{}", fdecl.name, info.name),
                disambiguator: (fn_hash << 32) | ((i as u64) + 1),
            };
            let sel = self.decl_span(info.span);
            let label = if is_param {
                let mut_kw = if info.mutable { "var " } else { "" };
                format!("{mut_kw}{}: {ty_str}", info.name)
            } else {
                let kw = if info.mutable { "var" } else { "let" };
                format!("{kw} {}: {ty_str}", info.name)
            };
            self.register_symbol(
                SymbolRecord {
                    id: id.clone(),
                    name: info.name.clone(),
                    location: SymbolLocation {
                        file: info.span.file,
                        full_span: info.span,
                        selection_span: sel,
                    },
                    label,
                    ty: ty_str,
                    container: Some(fn_owner.clone()),
                    mutable: info.mutable,
                },
                true,
            );
            local_symbols.push(Some(id));
        }

        let body_span = self
            .active_frag
            .as_ref()
            .map(|f| f.completion.body_span)
            .unwrap_or(fdecl.ast.span);
        for &lid in &thir.params {
            self.record_local_binding_for_completion(
                fdecl,
                &thir.locals,
                &local_symbols,
                lid,
                body_span,
                body_span.start,
                0,
            );
        }

        // Walk THIR body (and track closure capture sources back to outer locals).
        let empty_captures: Vec<Option<SymbolId>> = Vec::new();
        self.index_thir_expr(
            fref,
            fdecl,
            thir,
            &local_symbols,
            &empty_captures,
            &thir.body,
        );
    }

    fn index_thir_pat(
        &mut self,
        fdecl: &FnDecl<'a>,
        local_symbols: &[Option<SymbolId>],
        pat: &Pat,
    ) {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => {}
            PatKind::Binding(lid) | PatKind::RefBinding { local: lid, .. } => {
                if let Some(Some(sym_id)) = local_symbols.get(lid.0 as usize) {
                    let ty_str = format_ty(self.items, self.types, pat.ty, &fdecl.generics);
                    self.add_expr_ty(TypedSpanEntry {
                        span: pat.span,
                        ty: ty_str.clone(),
                        signature: None,
                        instantiation: None,
                        is_error: ty_contains_error(self.types, pat.ty),
                    });
                    if let Some(rec) = self.lookup_symbol(sym_id).cloned()
                        && pat.span != rec.location.selection_span
                    {
                        let origin_span = self.decl_span(pat.span);
                        let ref_kind = if self.is_shorthand_pun(origin_span) {
                            ReferenceKind::ShorthandLocalPun
                        } else {
                            ReferenceKind::Normal
                        };
                        self.add_ref(ReferenceEntry {
                            origin_span,
                            target: sym_id.clone(),
                            ty: ty_str,
                            signature: None,
                            instantiation: None,
                            is_error: ty_contains_error(self.types, pat.ty),
                            ref_kind,
                        });
                    }
                }
            }
            PatKind::Deref(inner)
            | PatKind::ErrorArm { inner, .. }
            | PatKind::UnionArm { inner, .. } => {
                self.index_thir_pat(fdecl, local_symbols, inner);
            }
            PatKind::Tuple(pats) => {
                for p in pats {
                    self.index_thir_pat(fdecl, local_symbols, p);
                }
            }
            PatKind::Adt {
                adt,
                variant,
                args,
                fields,
            } => {
                if !is_empty_span(pat.span) {
                    self.active_pat_adt_spans.insert(pat.span, (*adt, *variant));
                }
                let adt_decl = self.items.adt(*adt);
                let target_sym = if adt_decl.kind == AdtKind::Enum {
                    self.variant_symbols
                        .get(&(*adt, *variant))
                        .cloned()
                        .or_else(|| self.adt_symbols.get(adt.0 as usize).cloned())
                } else {
                    self.adt_symbols.get(adt.0 as usize).cloned()
                };
                if let Some(sym_id) = target_sym {
                    let seg_spans = self
                        .name_spans(pat.span.file)
                        .and_then(|ns| ns.pattern_path_spans.get(&pat.span))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let inst = build_adt_instantiation(
                        self.items,
                        self.types,
                        adt_decl,
                        args,
                        &fdecl.generics,
                    );
                    let ty_str = format_ty(self.items, self.types, pat.ty, &fdecl.generics);
                    if adt_decl.kind == AdtKind::Enum
                        && seg_spans.len() >= 2
                        && let Some(adt_sym) = self.adt_symbols.get(adt.0 as usize).cloned()
                    {
                        self.add_ref(ReferenceEntry {
                            origin_span: seg_spans[seg_spans.len() - 2],
                            target: adt_sym,
                            ty: ty_str.clone(),
                            signature: None,
                            instantiation: inst.clone(),
                            is_error: ty_contains_error(self.types, pat.ty),
                            ref_kind: ReferenceKind::Normal,
                        });
                    }
                    let span = seg_spans.last().copied().unwrap_or(pat.span);
                    self.add_ref(ReferenceEntry {
                        origin_span: span,
                        target: sym_id,
                        ty: ty_str,
                        signature: None,
                        instantiation: inst,
                        is_error: ty_contains_error(self.types, pat.ty),
                        ref_kind: ReferenceKind::Normal,
                    });
                }
                for p in fields {
                    self.index_thir_pat(fdecl, local_symbols, p);
                }
            }
        }
    }

    #[allow(clippy::only_used_in_recursion)]
    fn index_thir_expr(
        &mut self,
        fref: FnRef,
        fdecl: &FnDecl<'a>,
        thir: &ThirFn,
        local_symbols: &[Option<SymbolId>],
        capture_symbols: &[Option<SymbolId>],
        expr: &Expr,
    ) {
        let ty_str = format_ty(self.items, self.types, expr.ty, &fdecl.generics);
        let is_err = ty_contains_error(self.types, expr.ty);
        if !is_empty_span(expr.span) && !is_err {
            self.active_expr_tys.insert(expr.span, expr.ty);
        }
        self.add_expr_ty(TypedSpanEntry {
            span: expr.span,
            ty: ty_str.clone(),
            signature: None,
            instantiation: None,
            is_error: is_err,
        });

        match &expr.kind {
            ExprKind::Local(lid) => {
                if let Some(Some(sym_id)) = local_symbols.get(lid.0 as usize) {
                    let ref_kind = if self.is_shorthand_pun(expr.span) {
                        ReferenceKind::ShorthandLocalPun
                    } else {
                        ReferenceKind::Normal
                    };
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym_id.clone(),
                        ty: ty_str,
                        signature: None,
                        instantiation: None,
                        is_error: is_err,
                        ref_kind,
                    });
                }
            }
            ExprKind::Capture(idx) => {
                if let Some(Some(sym_id)) = capture_symbols.get(*idx as usize) {
                    let display_ty = self
                        .lookup_symbol(sym_id)
                        .map(|s| s.ty.clone())
                        .unwrap_or(ty_str);
                    let ref_kind = if self.is_shorthand_pun(expr.span) {
                        ReferenceKind::ShorthandLocalPun
                    } else {
                        ReferenceKind::Normal
                    };
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym_id.clone(),
                        ty: display_ty,
                        signature: None,
                        instantiation: None,
                        is_error: is_err,
                        ref_kind,
                    });
                }
            }
            ExprKind::Field {
                base,
                adt,
                variant,
                field,
                args,
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, base);
                if let Some(sym_id) = self.field_symbols.get(&(*adt, *variant, *field)).cloned() {
                    let adt_decl = self.items.adt(*adt);
                    let fname = adt_decl
                        .variants
                        .get(*variant as usize)
                        .and_then(|v| v.fields.get(*field as usize))
                        .map(|f| f.name.as_str())
                        .unwrap_or("");
                    let field_span = self.member_span(expr.span);
                    let inst = build_adt_instantiation(
                        self.items,
                        self.types,
                        adt_decl,
                        args,
                        &fdecl.generics,
                    );
                    self.add_ref(ReferenceEntry {
                        origin_span: field_span,
                        target: sym_id,
                        ty: ty_str,
                        signature: Some(format!(
                            "{fname}: {}",
                            format_ty(self.items, self.types, expr.ty, &fdecl.generics)
                        )),
                        instantiation: inst,
                        is_error: is_err,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
                ..
            } => {
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
                let callee_decl = self.items.func(*callee);
                let is_method = self.fn_containers.contains_key(callee);
                let has_self_receiver =
                    is_method && !args.is_empty() && callee_decl.self_ty.is_some();
                let inst = build_fn_instantiation(
                    self.items,
                    self.types,
                    callee_decl,
                    type_args,
                    &fdecl.generics,
                );
                let sig = format_fn_signature(
                    self.items,
                    self.types,
                    callee_decl,
                    Some((type_args, &fdecl.generics)),
                );
                let fn_ty = format_fn_type(
                    self.items,
                    self.types,
                    callee_decl,
                    Some((type_args, &fdecl.generics)),
                );
                if let Some(sym_id) = self.fn_symbols.get(callee.0 as usize).cloned() {
                    let has_explicit_call = self
                        .name_spans(expr.span.file)
                        .is_some_and(|ns| ns.call_callees.contains_key(&expr.span));
                    let (origin, qual_span) = self.call_target_and_qualifier(expr.span);
                    if !has_self_receiver && let Some(qspan) = qual_span {
                        self.index_qualifier_span(fdecl.module, callee_decl, qspan);
                    }
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: fn_ty,
                        signature: Some(sig),
                        instantiation: inst,
                        is_error: is_err,
                        ref_kind: if has_explicit_call {
                            ReferenceKind::Normal
                        } else {
                            ReferenceKind::Synthetic
                        },
                    });
                }
            }
            ExprKind::FnRef { func, type_args } => {
                let callee_decl = self.items.func(*func);
                if let Some(sym_id) = self.fn_symbols.get(func.0 as usize).cloned() {
                    let (origin, qual_span) = self.expr_head_target_and_qualifier(expr.span);
                    if let Some(qspan) = qual_span {
                        self.index_qualifier_span(fdecl.module, callee_decl, qspan);
                    }
                    let inst = build_fn_instantiation(
                        self.items,
                        self.types,
                        callee_decl,
                        type_args,
                        &fdecl.generics,
                    );
                    let sig = format_fn_signature(
                        self.items,
                        self.types,
                        callee_decl,
                        Some((type_args, &fdecl.generics)),
                    );
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: Some(sig),
                        instantiation: inst,
                        is_error: is_err,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ExprKind::TraitCall {
                trait_ref,
                trait_args,
                method_args,
                method,
                args,
                ..
            } => {
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
                if let Some(sym_id) = self
                    .trait_method_symbols
                    .get(&(*trait_ref, method.clone()))
                    .cloned()
                {
                    let has_explicit_call = self
                        .name_spans(expr.span.file)
                        .is_some_and(|ns| ns.call_callees.contains_key(&expr.span));
                    let (origin, _) = self.call_target_and_qualifier(expr.span);
                    let mut all_args = Vec::with_capacity(trait_args.len() + method_args.len());
                    for t in trait_args.iter().chain(method_args.iter()) {
                        all_args.push(format_ty(self.items, self.types, *t, &fdecl.generics));
                    }
                    let tr = self.items.trait_decl(*trait_ref);
                    let mut all_names: Vec<String> =
                        tr.generics.iter().map(|g| g.name.clone()).collect();
                    if let Some(mdecl) = tr.methods.iter().find(|m| m.name == *method) {
                        all_names.extend(mdecl.generics.iter().map(|g| g.name.clone()));
                    }
                    let inst = (!all_args.is_empty() && all_args.len() == all_names.len())
                        .then_some(GenericInstantiation {
                            param_names: all_names,
                            type_args: all_args,
                        });
                    let sig = self.lookup_symbol(&sym_id).map(|s| s.label.clone());
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: sig,
                        instantiation: inst,
                        is_error: is_err,
                        ref_kind: if has_explicit_call {
                            ReferenceKind::Normal
                        } else {
                            ReferenceKind::Synthetic
                        },
                    });
                }
            }
            ExprKind::ForeignCall { callee, args } => {
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
                if let Some(sym_id) = self.foreign_symbols.get(callee.0 as usize).cloned() {
                    let (origin, _) = self.call_target_and_qualifier(expr.span);
                    let sig = self.lookup_symbol(&sym_id).map(|s| s.label.clone());
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: sig,
                        instantiation: None,
                        is_error: is_err,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ExprKind::ForeignRef(callee) => {
                if let Some(sym_id) = self.foreign_symbols.get(callee.0 as usize).cloned() {
                    let (origin, _) = self.expr_head_target_and_qualifier(expr.span);
                    let sig = self.lookup_symbol(&sym_id).map(|s| s.label.clone());
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: sig,
                        instantiation: None,
                        is_error: is_err,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ExprKind::Adt {
                adt,
                variant,
                args,
                fields,
                ..
            } => {
                if !is_empty_span(expr.span) {
                    self.active_adt_record_spans
                        .insert(expr.span, (*adt, *variant));
                }
                for f in fields {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, f);
                }
                let adt_decl = self.items.adt(*adt);
                let target_sym = if adt_decl.kind == AdtKind::Enum {
                    self.variant_symbols
                        .get(&(*adt, *variant))
                        .cloned()
                        .or_else(|| self.adt_symbols.get(adt.0 as usize).cloned())
                } else {
                    self.adt_symbols.get(adt.0 as usize).cloned()
                };
                if let Some(sym_id) = target_sym {
                    let head = self.adt_expr_head(expr.span);
                    let (origin, qual_span) = self.expr_head_target_and_qualifier(head);
                    let inst = build_adt_instantiation(
                        self.items,
                        self.types,
                        adt_decl,
                        args,
                        &fdecl.generics,
                    );
                    // Record enum/module prefix if present (`Color` / `model.Color` in `model.Color.Red`).
                    if let Some(qspan) = qual_span {
                        let qsegs = self.expr_path_segments(qspan);
                        if adt_decl.kind == AdtKind::Enum {
                            if let Some((adt_span, _)) = qsegs.last().copied()
                                && let Some(adt_sym) = self.adt_symbols.get(adt.0 as usize).cloned()
                            {
                                self.add_ref(ReferenceEntry {
                                    origin_span: adt_span,
                                    target: adt_sym,
                                    ty: ty_str.clone(),
                                    signature: None,
                                    instantiation: inst.clone(),
                                    is_error: is_err,
                                    ref_kind: ReferenceKind::Normal,
                                });
                            }
                            if qsegs.len() >= 2
                                && let Some((mspan, mname_tok)) = qsegs.first().copied()
                                && let Some((msym, mname)) =
                                    self.resolve_module_qualifier_symbol(fdecl.module, mname_tok)
                            {
                                self.add_ref(ReferenceEntry {
                                    origin_span: mspan,
                                    target: msym,
                                    ty: format!("module {mname}"),
                                    signature: Some(format!("module {mname}")),
                                    instantiation: None,
                                    is_error: false,
                                    ref_kind: ReferenceKind::Normal,
                                });
                            }
                        } else if let Some((mspan, mname_tok)) = qsegs.first().copied()
                            && let Some((msym, mname)) =
                                self.resolve_module_qualifier_symbol(fdecl.module, mname_tok)
                        {
                            self.add_ref(ReferenceEntry {
                                origin_span: mspan,
                                target: msym,
                                ty: format!("module {mname}"),
                                signature: Some(format!("module {mname}")),
                                instantiation: None,
                                is_error: false,
                                ref_kind: ReferenceKind::Normal,
                            });
                        }
                    }
                    let has_explicit_head = origin != expr.span
                        || self
                            .name_spans(expr.span.file)
                            .is_some_and(|ns| ns.record_types.contains_key(&expr.span));
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: None,
                        instantiation: inst,
                        is_error: is_err,
                        ref_kind: if has_explicit_head {
                            ReferenceKind::Normal
                        } else {
                            ReferenceKind::Synthetic
                        },
                    });
                }
            }
            ExprKind::Closure { id, captures } => {
                let mut cap_syms = Vec::with_capacity(captures.len());
                for c in captures {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, c);
                    cap_syms.push(extract_captured_symbol(c, local_symbols, capture_symbols));
                }
                if let Some(cl) = thir.closures.get(id.0 as usize) {
                    let mod_path = self.mod_path(fdecl.module);
                    let fn_hash = fnv1a_32(&fdecl.name) as u64;
                    let mut cl_locals = Vec::with_capacity(cl.locals.len());
                    for (ci, info) in cl.locals.iter().enumerate() {
                        if info.name.is_empty()
                            || info.name.starts_with('\0')
                            || is_empty_span(info.span)
                        {
                            cl_locals.push(None);
                            continue;
                        }
                        let is_param = cl.params.contains(&LocalId(ci as u32));
                        let cl_ty = format_ty(self.items, self.types, info.ty, &fdecl.generics);
                        let sid = SymbolId {
                            module_path: mod_path.clone(),
                            kind: if is_param {
                                SymbolKind::Param
                            } else {
                                SymbolKind::Local
                            },
                            qualified_name: format!(
                                "{}::closure{}::{}",
                                fdecl.name, id.0, info.name
                            ),
                            disambiguator: (fn_hash << 32)
                                | (((id.0 as u64) + 1) << 16)
                                | ((ci as u64) + 1),
                        };
                        let sel = self.decl_span(info.span);
                        let label = if is_param {
                            format!("{}: {cl_ty}", info.name)
                        } else {
                            let kw = if info.mutable { "var" } else { "let" };
                            format!("{kw} {}: {cl_ty}", info.name)
                        };
                        self.register_symbol(
                            SymbolRecord {
                                id: sid.clone(),
                                name: info.name.clone(),
                                location: SymbolLocation {
                                    file: info.span.file,
                                    full_span: info.span,
                                    selection_span: sel,
                                },
                                label,
                                ty: cl_ty,
                                container: Some(format!("closure in {}", fdecl.name)),
                                mutable: info.mutable,
                            },
                            true,
                        );
                        cl_locals.push(Some(sid));
                    }
                    self.active_scope_depth += 1;
                    self.active_closure_stack.push(*id);
                    let cl_depth = self.active_scope_depth;
                    for &pid in &cl.params {
                        self.record_local_binding_for_completion(
                            fdecl,
                            &cl.locals,
                            &cl_locals,
                            pid,
                            cl.body.span,
                            cl.body.span.start,
                            cl_depth,
                        );
                    }
                    self.index_thir_expr(fref, fdecl, thir, &cl_locals, &cap_syms, &cl.body);
                    self.active_closure_stack.pop();
                    self.active_scope_depth -= 1;
                }
            }
            ExprKind::Block(stmts) => {
                self.active_scope_depth += 1;
                let block_depth = self.active_scope_depth;
                let active_locals = self
                    .active_closure_stack
                    .last()
                    .and_then(|cid| thir.closures.get(cid.0 as usize))
                    .map(|c| c.locals.as_slice())
                    .unwrap_or(&thir.locals);
                let scope_span = if is_empty_span(expr.span) {
                    self.active_frag
                        .as_ref()
                        .map(|f| f.completion.body_span)
                        .unwrap_or(fdecl.ast.span)
                } else {
                    expr.span
                };
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => {
                            self.index_thir_pat(fdecl, local_symbols, pattern);
                            self.index_thir_expr(
                                fref,
                                fdecl,
                                thir,
                                local_symbols,
                                capture_symbols,
                                init,
                            );
                            // A `let` binding enters scope strictly after its initializer
                            // completes (separated by `;` or statement boundary), never at
                            // the end of the initializer expression itself.
                            let avail = init.span.end.max(pattern.span.end).saturating_add(1);
                            self.record_pat_bindings_for_completion(
                                fdecl,
                                active_locals,
                                local_symbols,
                                pattern,
                                scope_span,
                                avail,
                                block_depth,
                            );
                        }
                        Stmt::Expr(e) | Stmt::Defer(e) => {
                            self.index_thir_expr(
                                fref,
                                fdecl,
                                thir,
                                local_symbols,
                                capture_symbols,
                                e,
                            );
                        }
                    }
                }
                self.active_scope_depth -= 1;
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, cond);
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, then);
                if let Some(o) = otherwise {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, o);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, scrutinee);
                let active_locals = self
                    .active_closure_stack
                    .last()
                    .and_then(|cid| thir.closures.get(cid.0 as usize))
                    .map(|c| c.locals.as_slice())
                    .unwrap_or(&thir.locals);
                for arm in arms {
                    self.index_thir_pat(fdecl, local_symbols, &arm.pattern);
                    self.active_scope_depth += 1;
                    let arm_depth = self.active_scope_depth;
                    let arm_scope = arm
                        .guard
                        .as_ref()
                        .map_or(arm.body.span, |g| g.span.join(arm.body.span));
                    self.record_pat_bindings_for_completion(
                        fdecl,
                        active_locals,
                        local_symbols,
                        &arm.pattern,
                        arm_scope,
                        arm_scope.start,
                        arm_depth,
                    );
                    if let Some(g) = &arm.guard {
                        self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, g);
                    }
                    self.index_thir_expr(
                        fref,
                        fdecl,
                        thir,
                        local_symbols,
                        capture_symbols,
                        &arm.body,
                    );
                    self.active_scope_depth -= 1;
                }
            }
            ExprKind::While { cond, body } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, cond);
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, body);
            }
            ExprKind::TupleField { base: e, .. }
            | ExprKind::Deref(e)
            | ExprKind::ScopeDeref { ptr: e, .. }
            | ExprKind::ScopePlace { value: e, .. }
            | ExprKind::ScopeTryPlace { value: e, .. }
            | ExprKind::UnsizeDyn { expr: e, .. }
            | ExprKind::PoolLen { pool: e }
            | ExprKind::ScopeMerge { body: e, .. }
            | ExprKind::ForClose { body: e, .. }
            | ExprKind::CellNew { value: e }
            | ExprKind::CellGet { cell: e }
            | ExprKind::Borrow { place: e, .. }
            | ExprKind::AddrOf { place: e, .. }
            | ExprKind::PtrCast { operand: e }
            | ExprKind::UnsafeBlock(e)
            | ExprKind::SyncBlock(e)
            | ExprKind::SerialBlock { body: e, .. }
            | ExprKind::TaskWait(e)
            | ExprKind::TaskCancel(e)
            | ExprKind::Len(e)
            | ExprKind::Unary { operand: e, .. }
            | ExprKind::Convert { operand: e }
            | ExprKind::ErrorInject { value: e, .. }
            | ExprKind::UnionInject { value: e }
            | ExprKind::Try(e)
            | ExprKind::CtEval(e)
            | ExprKind::ArrayRepeat(e)
            | ExprKind::LabeledBlock(e)
            | ExprKind::Loop(e) => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, e);
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::PoolPut { pool: a, value: b }
            | ExprKind::PoolGet {
                pool: a, key: b, ..
            }
            | ExprKind::PoolRemove { pool: a, key: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::Assign {
                place: a, value: b, ..
            }
            | ExprKind::Swap { left: a, right: b }
            | ExprKind::Replace { place: a, value: b } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, b);
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, place);
                if let Some(s) = start {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, s);
                }
                if let Some(e) = end {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, e);
                }
            }
            ExprKind::IndirectCall { callee: head, args }
            | ExprKind::ClosureCall {
                closure: head,
                args,
                ..
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, head);
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
            }
            ExprKind::DynCall {
                object: head,
                slot,
                args,
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, head);
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
                let trait_ref = self.peel_dyn_trait_ref(head.ty);
                if let Some(tr_ref) = trait_ref {
                    let tr = self.items.trait_decl(tr_ref);
                    if let Some(mdecl) = tr.methods.get(*slot as usize)
                        && let Some(sym_id) = self
                            .trait_method_symbols
                            .get(&(tr_ref, mdecl.name.clone()))
                            .cloned()
                    {
                        let has_explicit_call = self
                            .name_spans(expr.span.file)
                            .is_some_and(|ns| ns.call_callees.contains_key(&expr.span));
                        let (origin, _) = self.call_target_and_qualifier(expr.span);
                        let sig = self.lookup_symbol(&sym_id).map(|s| s.label.clone());
                        self.add_ref(ReferenceEntry {
                            origin_span: origin,
                            target: sym_id,
                            ty: ty_str,
                            signature: sig,
                            instantiation: None,
                            is_error: is_err,
                            ref_kind: if has_explicit_call {
                                ReferenceKind::Normal
                            } else {
                                ReferenceKind::Synthetic
                            },
                        });
                    }
                }
            }
            ExprKind::Intrinsic { args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
                }
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, g);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                self.index_thir_expr(
                    fref,
                    fdecl,
                    thir,
                    local_symbols,
                    capture_symbols,
                    reservation,
                );
                for c in captures {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, c);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, c);
                    }
                    self.index_thir_pat(fdecl, local_symbols, &arm.pat);
                    self.index_thir_expr(
                        fref,
                        fdecl,
                        thir,
                        local_symbols,
                        capture_symbols,
                        &arm.handler,
                    );
                }
            }
            ExprKind::Break(_, opt) | ExprKind::Return(opt) => {
                if let Some(e) = opt {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, e);
                }
            }
            ExprKind::ConstGeneric(idx) => {
                if let Some(g) = fdecl.generics.get(*idx as usize)
                    && let Some(frag) = self.active_frag.as_ref()
                    && let Some(sym) = frag
                        .local_symbols
                        .values()
                        .find(|s| s.id.kind == SymbolKind::GenericParam && s.name == g.name)
                        .map(|s| s.id.clone())
                {
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym,
                        ty: ty_str,
                        signature: None,
                        instantiation: None,
                        is_error: is_err,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ExprKind::Lit(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }

    fn peel_dyn_trait_ref(&self, mut ty: Ty) -> Option<TraitRef> {
        for _ in 0..4 {
            match self.types.data(ty) {
                TyData::Dyn { trait_ref, .. } | TyData::BoxDyn { trait_ref, .. } => {
                    return Some(*trait_ref);
                }
                TyData::Ref { pointee, .. } | TyData::ScopePtr { pointee, .. } => {
                    ty = *pointee;
                }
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
                | TyData::RawPtr { .. }
                | TyData::Opaque(_)
                | TyData::ErrorUnion { .. }
                | TyData::FnPtr { .. }
                | TyData::Closure { .. }
                | TyData::ImplCallable { .. }
                | TyData::OpaqueReturn { .. }
                | TyData::DynCallable { .. }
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

    fn index_scope_refs_in_span(
        &mut self,
        owner_span: Span,
        gmap: &HashMap<String, SymbolId>,
        local_name_map: Option<&HashMap<String, SymbolId>>,
    ) {
        let Some(ns) = self.name_spans(owner_span.file) else {
            return;
        };
        let matching: Vec<(String, Span)> = ns
            .scope_refs
            .iter()
            .filter_map(|(path, spans)| {
                let first_name = path.first()?;
                let first_span = *spans.first()?;
                if first_span.file == owner_span.file
                    && first_span.start >= owner_span.start
                    && first_span.end <= owner_span.end
                {
                    Some((first_name.clone(), first_span))
                } else {
                    None
                }
            })
            .collect();
        for (name, span) in matching {
            let target = gmap
                .get(&name)
                .cloned()
                .or_else(|| local_name_map.and_then(|m| m.get(&name).cloned()));
            if let Some(sym_id) = target {
                let ty = self
                    .lookup_symbol(&sym_id)
                    .map(|s| s.ty.clone())
                    .unwrap_or_else(|| format!("@{name}"));
                self.add_ref(ReferenceEntry {
                    origin_span: span,
                    target: sym_id,
                    ty,
                    signature: None,
                    instantiation: None,
                    is_error: false,
                    ref_kind: ReferenceKind::Normal,
                });
            }
        }
    }

    fn index_fn_post_thir_refs(&mut self, fdecl: &FnDecl<'a>, gmap: &HashMap<String, SymbolId>) {
        // Build local scope-variable map (params/locals in this function) for `@w` / `serial @w` / `x@p`.
        let local_name_map: HashMap<String, SymbolId> = self
            .active_frag
            .as_ref()
            .map(|frag| {
                frag.local_symbols
                    .values()
                    .filter(|s| matches!(s.id.kind, SymbolKind::Param | SymbolKind::Local))
                    .map(|s| (s.name.clone(), s.id.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.index_scope_refs_in_span(fdecl.ast.span, gmap, Some(&local_name_map));

        // Walk AST body to cover inferred record literals `.{ x: 1 }`, enum record variants
        // `E.V { x: 1 }`, record pattern fields `Point { x: a }` / `Point { x }`, and module `const`s.
        let existing_ref_spans: HashSet<Span> = self
            .active_frag
            .as_ref()
            .map(|f| f.refs.iter().map(|r| r.origin_span).collect())
            .unwrap_or_default();
        match &fdecl.ast.body {
            ast::FunctionBody::Block(b) => {
                self.walk_block_post_thir(fdecl.module, b, &local_name_map, &existing_ref_spans);
            }
            ast::FunctionBody::Expression(e) => {
                self.walk_expr_post_thir(fdecl.module, e, &local_name_map, &existing_ref_spans);
            }
            ast::FunctionBody::Declaration => {}
        }
    }

    fn walk_block_post_thir(
        &mut self,
        midx: ModIdx,
        block: &ast::Block,
        local_name_map: &HashMap<String, SymbolId>,
        existing_ref_spans: &HashSet<Span>,
    ) {
        for stmt in &block.statements {
            match &stmt.kind {
                ast::StmtKind::Binding { pattern, value, .. } => {
                    self.walk_pat_post_thir(midx, pattern);
                    self.walk_expr_post_thir(midx, value, local_name_map, existing_ref_spans);
                }
                ast::StmtKind::Assign { target, value, .. }
                | ast::StmtKind::CoalesceAssign { target, value }
                | ast::StmtKind::XorAssign { target, value } => {
                    self.walk_expr_post_thir(midx, target, local_name_map, existing_ref_spans);
                    self.walk_expr_post_thir(midx, value, local_name_map, existing_ref_spans);
                }
                ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => {
                    self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                }
                ast::StmtKind::Defer(b) => {
                    self.walk_block_post_thir(midx, b, local_name_map, existing_ref_spans);
                }
                ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
            }
        }
        if let Some(tail) = &block.tail {
            self.walk_expr_post_thir(midx, tail, local_name_map, existing_ref_spans);
        }
    }

    fn walk_pat_post_thir(&mut self, midx: ModIdx, pat: &ast::Pattern) {
        match &pat.kind {
            ast::PatternKind::RecordConstructor { path, fields, .. } => {
                let resolved = self
                    .active_pat_adt_spans
                    .get(&pat.span)
                    .copied()
                    .or_else(|| {
                        if let Some(adt_ref) = self.items.resolve_adt_of(midx, path, self.types) {
                            Some((adt_ref, 0))
                        } else if path.len() >= 2 {
                            let adt_ref = self.items.resolve_adt_of(
                                midx,
                                &path[..path.len() - 1],
                                self.types,
                            )?;
                            let vname = path.last()?;
                            let vi = self
                                .items
                                .adt(adt_ref)
                                .variants
                                .iter()
                                .position(|v| &v.name == vname)?;
                            Some((adt_ref, vi as u32))
                        } else {
                            None
                        }
                    });
                if let Some((adt_ref, variant_idx)) = resolved {
                    let adt = self.items.adt(adt_ref);
                    if let Some(v) = adt.variants.get(variant_idx as usize) {
                        for f in fields {
                            if let Some((fi, fdecl)) = v
                                .fields
                                .iter()
                                .enumerate()
                                .find(|(_, fd)| fd.name == f.name)
                                && let Some(sym_id) = self
                                    .field_symbols
                                    .get(&(adt_ref, variant_idx, fi as u32))
                                    .cloned()
                            {
                                let fspan = self.decl_span(f.span);
                                let fty = format_ty(
                                    self.items,
                                    self.types,
                                    fdecl.ty,
                                    &adt.generic_bounds,
                                );
                                let ref_kind = if self.is_shorthand_pun(fspan) {
                                    ReferenceKind::ShorthandFieldPun
                                } else {
                                    ReferenceKind::Normal
                                };
                                self.add_ref(ReferenceEntry {
                                    origin_span: fspan,
                                    target: sym_id,
                                    ty: fty,
                                    signature: None,
                                    instantiation: None,
                                    is_error: false,
                                    ref_kind,
                                });
                            }
                        }
                    }
                }
                for f in fields {
                    self.walk_pat_post_thir(midx, &f.pattern);
                }
            }
            ast::PatternKind::Constructor { arguments, .. } => {
                for p in arguments {
                    self.walk_pat_post_thir(midx, p);
                }
            }
            ast::PatternKind::Tuple(fields) => {
                for p in fields {
                    self.walk_pat_post_thir(midx, p);
                }
            }
            ast::PatternKind::BindRef { pattern, .. }
            | ast::PatternKind::BindSome { pattern }
            | ast::PatternKind::Deref { pattern, .. }
            | ast::PatternKind::ErrorArm { pattern, .. } => {
                self.walk_pat_post_thir(midx, pattern);
            }
            ast::PatternKind::Wildcard
            | ast::PatternKind::Name(_)
            | ast::PatternKind::Literal(_) => {}
        }
    }

    fn walk_expr_post_thir(
        &mut self,
        midx: ModIdx,
        expr: &ast::Expr,
        local_name_map: &HashMap<String, SymbolId>,
        existing_ref_spans: &HashSet<Span>,
    ) {
        match &expr.kind {
            ast::ExprKind::Record { ty, base, fields } => {
                // Handle inferred record literals `.{ x: 1 }` and enum record variants `E.V { x: 1 }`
                // that AST-only `index_expr_ast_types` could not resolve.
                if let Some(&(adt_ref, variant_idx)) = self.active_adt_record_spans.get(&expr.span)
                {
                    let adt = self.items.adt(adt_ref);
                    if let Some(v) = adt.variants.get(variant_idx as usize) {
                        for f in fields {
                            let fspan = self.decl_span(f.span);
                            // Skip if AST-only pass already emitted this field reference on variant 0.
                            if ty.is_some()
                                && variant_idx == 0
                                && existing_ref_spans.contains(&fspan)
                            {
                                continue;
                            }
                            if let Some((fi, fdecl)) = v
                                .fields
                                .iter()
                                .enumerate()
                                .find(|(_, fd)| fd.name == f.name)
                                && let Some(sym_id) = self
                                    .field_symbols
                                    .get(&(adt_ref, variant_idx, fi as u32))
                                    .cloned()
                            {
                                let fty = format_ty(
                                    self.items,
                                    self.types,
                                    fdecl.ty,
                                    &adt.generic_bounds,
                                );
                                let ref_kind = if self.is_shorthand_pun(fspan) {
                                    ReferenceKind::ShorthandFieldPun
                                } else {
                                    ReferenceKind::Normal
                                };
                                self.add_ref(ReferenceEntry {
                                    origin_span: fspan,
                                    target: sym_id,
                                    ty: fty,
                                    signature: None,
                                    instantiation: None,
                                    is_error: false,
                                    ref_kind,
                                });
                            }
                        }
                    }
                }
                if let Some(t) = ty {
                    self.walk_expr_post_thir(midx, t, local_name_map, existing_ref_spans);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.walk_expr_post_thir(midx, v, local_name_map, existing_ref_spans);
                    }
                }
                if let Some(b) = base {
                    self.walk_expr_post_thir(midx, b, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Name(name) => {
                if !existing_ref_spans.contains(&expr.span)
                    && !local_name_map.contains_key(name)
                    && let Some(ItemRef::Const(cref)) =
                        self.items.lookup_item(midx, std::slice::from_ref(name))
                    && let Some(sym_id) = self.const_symbols.get(cref.0 as usize).cloned()
                {
                    let ty = self
                        .lookup_symbol(&sym_id)
                        .map(|s| s.ty.clone())
                        .unwrap_or_default();
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym_id,
                        ty,
                        signature: None,
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
            ast::ExprKind::Member { object, member } => {
                let mspan = self.member_span(expr.span);
                if !existing_ref_spans.contains(&mspan)
                    && let ast::MemberName::Name(member_name) = member
                    && let ast::ExprKind::Name(mod_alias) = &object.kind
                    && let Some(ItemRef::Const(cref)) = self
                        .items
                        .lookup_item(midx, &[mod_alias.clone(), member_name.clone()])
                    && let Some(sym_id) = self.const_symbols.get(cref.0 as usize).cloned()
                {
                    if let Some((msym, mname)) =
                        self.resolve_module_qualifier_symbol(midx, mod_alias)
                    {
                        self.add_ref(ReferenceEntry {
                            origin_span: object.span,
                            target: msym,
                            ty: format!("module {mname}"),
                            signature: Some(format!("module {mname}")),
                            instantiation: None,
                            is_error: false,
                            ref_kind: ReferenceKind::Normal,
                        });
                    }
                    let ty = self
                        .lookup_symbol(&sym_id)
                        .map(|s| s.ty.clone())
                        .unwrap_or_default();
                    self.add_ref(ReferenceEntry {
                        origin_span: mspan,
                        target: sym_id,
                        ty,
                        signature: None,
                        instantiation: None,
                        is_error: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                } else {
                    self.walk_expr_post_thir(midx, object, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Block { block: b, .. }
            | ast::ExprKind::Unsafe(b)
            | ast::ExprKind::SyncBlock { block: b }
            | ast::ExprKind::Loop { body: b, .. }
            | ast::ExprKind::Merge { body: b, .. }
            | ast::ExprKind::SerialBlock { body: b, .. }
            | ast::ExprKind::MetaBlock { block: b, .. } => {
                self.walk_block_post_thir(midx, b, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) => {
                        self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                    }
                    ast::Condition::Let { pattern, value } => {
                        self.walk_pat_post_thir(midx, pattern);
                        self.walk_expr_post_thir(midx, value, local_name_map, existing_ref_spans);
                    }
                }
                self.walk_block_post_thir(midx, then_body, local_name_map, existing_ref_spans);
                if let Some(eb) = else_body {
                    self.walk_expr_post_thir(midx, eb, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) => {
                        self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                    }
                    ast::Condition::Let { pattern, value } => {
                        self.walk_pat_post_thir(midx, pattern);
                        self.walk_expr_post_thir(midx, value, local_name_map, existing_ref_spans);
                    }
                }
                self.walk_block_post_thir(midx, body, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                self.walk_pat_post_thir(midx, pattern);
                self.walk_expr_post_thir(midx, iterable, local_name_map, existing_ref_spans);
                self.walk_block_post_thir(midx, body, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::Match { value, arms } => {
                self.walk_expr_post_thir(midx, value, local_name_map, existing_ref_spans);
                for arm in arms {
                    self.walk_pat_post_thir(midx, &arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.walk_expr_post_thir(midx, g, local_name_map, existing_ref_spans);
                    }
                    self.walk_expr_post_thir(midx, &arm.body, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Closure { body, .. } => {
                self.walk_expr_post_thir(midx, body, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.walk_expr_post_thir(midx, callee, local_name_map, existing_ref_spans);
                for a in arguments {
                    self.walk_expr_post_thir(midx, &a.value, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::TypeApply { callee, .. } => {
                self.walk_expr_post_thir(midx, callee, local_name_map, existing_ref_spans);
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
            }
            | ast::ExprKind::ArrayRepeat {
                value: left,
                length: right,
            } => {
                self.walk_expr_post_thir(midx, left, local_name_map, existing_ref_spans);
                self.walk_expr_post_thir(midx, right, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::Not { expr: e }
            | ast::ExprKind::Neg { expr: e }
            | ast::ExprKind::Borrow { expr: e, .. }
            | ast::ExprKind::AddrOf { expr: e, .. }
            | ast::ExprKind::Deref { expr: e }
            | ast::ExprKind::Place { expr: e, .. }
            | ast::ExprKind::Propagate { expr: e }
            | ast::ExprKind::NumericCast { expr: e, .. }
            | ast::ExprKind::Ascribed { value: e, .. }
            | ast::ExprKind::Group(e)
            | ast::ExprKind::MetaEval(e)
            | ast::ExprKind::MetaSplice(e) => {
                self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
            }
            ast::ExprKind::OptionalChain {
                expr: base,
                postfix,
            } => {
                self.walk_expr_post_thir(midx, base, local_name_map, existing_ref_spans);
                for step in postfix {
                    match step {
                        ast::ChainStep::Index { index, .. } => {
                            self.walk_expr_post_thir(
                                midx,
                                index,
                                local_name_map,
                                existing_ref_spans,
                            );
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.walk_expr_post_thir(
                                    midx,
                                    s,
                                    local_name_map,
                                    existing_ref_spans,
                                );
                            }
                            if let Some(e) = end {
                                self.walk_expr_post_thir(
                                    midx,
                                    e,
                                    local_name_map,
                                    existing_ref_spans,
                                );
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.walk_expr_post_thir(
                                    midx,
                                    &a.value,
                                    local_name_map,
                                    existing_ref_spans,
                                );
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::NumericCast { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {}
                    }
                }
            }
            ast::ExprKind::Go { body, .. } => match body {
                ast::GoBody::Expr(e) => {
                    self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                }
                ast::GoBody::Block(b) => {
                    self.walk_block_post_thir(midx, b, local_name_map, existing_ref_spans);
                }
            },
            ast::ExprKind::Tuple(elems) | ast::ExprKind::Array(elems) => {
                for e in elems {
                    self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                self.walk_expr_post_thir(midx, object, local_name_map, existing_ref_spans);
                if let Some(s) = start {
                    self.walk_expr_post_thir(midx, s, local_name_map, existing_ref_spans);
                }
                if let Some(e) = end {
                    self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
                if let Some(e) = opt {
                    self.walk_expr_post_thir(midx, e, local_name_map, existing_ref_spans);
                }
            }
            ast::ExprKind::Select { arms } => {
                for arm in arms {
                    self.walk_pat_post_thir(midx, &arm.pattern);
                    self.walk_expr_post_thir(
                        midx,
                        &arm.candidate,
                        local_name_map,
                        existing_ref_spans,
                    );
                    self.walk_expr_post_thir(
                        midx,
                        &arm.handler,
                        local_name_map,
                        existing_ref_spans,
                    );
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    fn index_qualifier_span(
        &mut self,
        caller_mod: ModIdx,
        callee_decl: &FnDecl<'a>,
        qual_span: Span,
    ) {
        let segs = self.expr_path_segments(qual_span);
        if segs.is_empty() {
            return;
        }
        let (first_span, first_ident) = segs[0];
        // Check imported module alias (`model` in `model.value()` or `model.Pair.new()`).
        if let Some((msym, mname)) = self.resolve_module_qualifier_symbol(caller_mod, first_ident) {
            self.add_ref(ReferenceEntry {
                origin_span: first_span,
                target: msym,
                ty: format!("module {mname}"),
                signature: Some(format!("module {mname}")),
                instantiation: None,
                is_error: false,
                ref_kind: ReferenceKind::Normal,
            });
            if segs.len() == 1 {
                return;
            }
        }
        // Check static type/trait qualifier (`Pair.new()` or `model.Pair.new()`).
        let segment_names: Vec<String> = segs.iter().map(|(_, s)| (*s).to_owned()).collect();
        if let Some(item_ref) = self.items.lookup_item(caller_mod, &segment_names)
            && let Some(sym_id) = self.symbol_for_item_ref(item_ref)
            && let Some((last_span, _)) = segs.last().copied()
        {
            let ty_str = self
                .lookup_symbol(&sym_id)
                .map(|s| s.ty.clone())
                .unwrap_or_else(|| callee_decl.name.clone());
            self.add_ref(ReferenceEntry {
                origin_span: last_span,
                target: sym_id,
                ty: ty_str,
                signature: None,
                instantiation: None,
                is_error: false,
                ref_kind: ReferenceKind::Normal,
            });
        }
    }

    fn adt_completion_key(&self, adt_ref: AdtRef) -> String {
        let adt = self.items.adt(adt_ref);
        let mod_path = self.mod_path(adt.module);
        format!("{mod_path}::{}", adt.name)
    }

    fn resolve_ty_adt_keys(&self, ty: Ty) -> (Option<String>, Option<String>) {
        self.resolve_ty_adt_keys_depth(ty, 0)
    }

    fn resolve_ty_adt_keys_depth(&self, ty: Ty, depth: usize) -> (Option<String>, Option<String>) {
        if depth >= 12 {
            return (None, None);
        }
        let resolved = resolve_best_effort(self.types, ty);
        match self.types.data(resolved) {
            TyData::Adt { adt, .. } => (Some(self.adt_completion_key(*adt)), None),
            TyData::Ref { pointee, .. }
            | TyData::ScopePtr { pointee, .. }
            | TyData::RawPtr { pointee, .. } => self.resolve_ty_adt_keys_depth(*pointee, depth + 1),
            TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) => {
                let (elem_adt, _) = self.resolve_ty_adt_keys_depth(*element, depth + 1);
                (None, elem_adt)
            }
            TyData::Opaque(op) => match op {
                OpaqueKind::Vec(element) | OpaqueKind::VecIntoIter(element) => {
                    let (elem_adt, _) = self.resolve_ty_adt_keys_depth(*element, depth + 1);
                    (None, elem_adt)
                }
                OpaqueKind::Mutex(_)
                | OpaqueKind::MutexGuard(_)
                | OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::Pool(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::Cell(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskGroup
                | OpaqueKind::AsyncTaskReservation { .. } => (None, None),
            },
            TyData::ErrorUnion { ok, .. } => self.resolve_ty_adt_keys_depth(*ok, depth + 1),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Tuple(_)
            | TyData::Union { .. }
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
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => (None, None),
        }
    }

    fn record_fn_generic_completions(
        &mut self,
        fdecl: &FnDecl<'a>,
        gmap: &HashMap<String, SymbolId>,
    ) {
        let mod_path = self.mod_path(fdecl.module);
        let mut records = Vec::new();
        for (name, sym_id) in gmap {
            let loc = self.lookup_symbol(sym_id).map(|r| r.location.clone());
            records.push(CompletionItemRecord {
                name: name.clone(),
                kind: SymbolKind::GenericParam,
                ty: name.clone(),
                signature: None,
                detail: format!("type param {name}"),
                visibility: CompletionVisibility::Local,
                symbol: Some(sym_id.clone()),
                location: loc,
                container: Some(format!("fn {}", fdecl.name)),
                decl_module: mod_path.clone(),
                has_self: false,
                is_trait_method: false,
                is_record_variant: false,
                adt_key: None,
                elem_adt_key: None,
            });
        }
        records.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(frag) = self.active_frag.as_mut() {
            frag.completion.generic_params = records;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_local_binding_for_completion(
        &mut self,
        fdecl: &FnDecl<'a>,
        locals: &[crate::thir::LocalInfo],
        local_symbols: &[Option<SymbolId>],
        lid: LocalId,
        scope_span: Span,
        available_from: usize,
        depth: u32,
    ) {
        let Some(info) = locals.get(lid.0 as usize) else {
            return;
        };
        if info.name.is_empty() || info.name.starts_with('\0') {
            return;
        }
        let Some(Some(sym_id)) = local_symbols.get(lid.0 as usize) else {
            return;
        };
        let Some(rec) = self.lookup_symbol(sym_id).cloned() else {
            return;
        };
        let mod_path = self.mod_path(fdecl.module);
        let detail = rec.ty.clone();
        let (adt_key, elem_adt_key) = self.resolve_ty_adt_keys(info.ty);
        self.active_local_ty_scopes.push((
            info.name.clone(),
            scope_span,
            available_from,
            depth,
            info.ty,
        ));
        if let Some(frag) = self.active_frag.as_mut() {
            frag.completion.local_bindings.push(LocalScopeBinding {
                record: CompletionItemRecord {
                    name: rec.name,
                    kind: rec.id.kind,
                    ty: rec.ty,
                    signature: None,
                    detail,
                    visibility: CompletionVisibility::Local,
                    symbol: Some(rec.id),
                    location: Some(rec.location),
                    container: rec.container,
                    decl_module: mod_path,
                    has_self: false,
                    is_trait_method: false,
                    is_record_variant: false,
                    adt_key,
                    elem_adt_key,
                },
                scope_span,
                available_from,
                depth,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_pat_bindings_for_completion(
        &mut self,
        fdecl: &FnDecl<'a>,
        locals: &[crate::thir::LocalInfo],
        local_symbols: &[Option<SymbolId>],
        pat: &Pat,
        scope_span: Span,
        available_from: usize,
        depth: u32,
    ) {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => {}
            PatKind::Binding(lid) | PatKind::RefBinding { local: lid, .. } => {
                self.record_local_binding_for_completion(
                    fdecl,
                    locals,
                    local_symbols,
                    *lid,
                    scope_span,
                    available_from,
                    depth,
                );
            }
            PatKind::Deref(inner)
            | PatKind::ErrorArm { inner, .. }
            | PatKind::UnionArm { inner, .. } => {
                self.record_pat_bindings_for_completion(
                    fdecl,
                    locals,
                    local_symbols,
                    inner,
                    scope_span,
                    available_from,
                    depth,
                );
            }
            PatKind::Tuple(pats) | PatKind::Adt { fields: pats, .. } => {
                for p in pats {
                    self.record_pat_bindings_for_completion(
                        fdecl,
                        locals,
                        local_symbols,
                        p,
                        scope_span,
                        available_from,
                        depth,
                    );
                }
            }
        }
    }

    fn populate_completion_catalog(&mut self) {
        for (mi, m_in) in self.modules.iter().enumerate() {
            let midx = ModIdx(mi as u32);
            let mod_path = self.mod_path(midx);
            self.index
                .completion_catalog
                .file_module_path
                .insert(m_in.file_id, mod_path.clone());

            let ms = self.items.modules.get(mi);
            let mut mod_entries: Vec<CompletionItemRecord> = Vec::new();
            let mut seen_mod_names: HashSet<String> = HashSet::new();
            let mut file_imports: Vec<ImportCompletionEntry> = Vec::new();

            for item in &m_in.ast.items {
                match &item.kind {
                    ast::ItemKind::Import(imp) => {
                        let alias = imp
                            .alias
                            .as_deref()
                            .or_else(|| imp.path.last().map(String::as_str))
                            .unwrap_or("");
                        if alias.is_empty() {
                            continue;
                        }
                        let target_mod =
                            ms.and_then(|m| m.imports.get(alias).copied()).or_else(|| {
                                let joined = imp.path.join(".");
                                self.items.mod_by_path.get(&joined).copied()
                            });
                        if let Some(target_midx) = target_mod {
                            let target_path = self.mod_path(target_midx);
                            let target_sym = self.mod_symbols.get(target_midx.0 as usize).cloned();
                            let (seg_spans, alias_span) = self
                                .name_spans(item.span.file)
                                .and_then(|ns| ns.import_spans.get(&item.span))
                                .map(|(s, a)| (s.as_slice(), *a))
                                .unwrap_or((&[], None));
                            let sel = alias_span
                                .or_else(|| seg_spans.last().copied())
                                .unwrap_or(item.span);
                            file_imports.push(ImportCompletionEntry {
                                alias: alias.to_owned(),
                                target_module_path: target_path,
                                symbol: target_sym,
                                location: Some(SymbolLocation {
                                    file: item.span.file,
                                    full_span: item.span,
                                    selection_span: sel,
                                }),
                            });
                        }
                    }
                    ast::ItemKind::Function(f) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &f.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Aggregate(a) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &a.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Enum(e) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &e.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Trait(t) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &t.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::TypeAlias(ta) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &ta.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Const(c) => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &c.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Extern { function, .. } => {
                        self.push_module_completion_item(
                            midx,
                            &mod_path,
                            &function.name,
                            &mut seen_mod_names,
                            &mut mod_entries,
                        );
                    }
                    ast::ItemKind::Impl(_) | ast::ItemKind::Meta(_) => {}
                }
            }

            self.index
                .completion_catalog
                .module_items
                .insert(mod_path, mod_entries);
            self.index
                .completion_catalog
                .file_imports
                .insert(m_in.file_id, file_imports);
        }

        // Populate ADT member catalogs (fields, enum variants, inline + inherent + trait methods).
        let adt_count = self.items.adts.len();
        for ai in 0..adt_count {
            let adt_ref = AdtRef(ai as u32);
            let adt = &self.items.adts[ai];
            let adt_mod_path = self.mod_path(adt.module);
            let adt_key = self.adt_completion_key(adt_ref);
            let container = Some(format!("{} {}", adt_kind_kw(adt.kind), adt.name));
            let mut cat = AdtCompletionCatalog {
                module_path: adt_mod_path.clone(),
                is_enum: adt.kind == AdtKind::Enum,
                fields: Vec::new(),
                variants: Vec::new(),
                methods: Vec::new(),
                generic_impl_methods: Vec::new(),
            };

            if adt.kind == AdtKind::Record
                && let Some(v0) = adt.variants.first()
            {
                let user_count = adt.user_field_count(0);
                for (fi, fdecl) in v0.fields[..user_count].iter().enumerate() {
                    let sym_id = self.field_symbols.get(&(adt_ref, 0, fi as u32)).cloned();
                    let loc = sym_id
                        .as_ref()
                        .and_then(|id| self.lookup_symbol(id))
                        .map(|r| r.location.clone());
                    let ty_str = format_ty(self.items, self.types, fdecl.ty, &adt.generic_bounds);
                    let (f_adt_key, f_elem_adt_key) = self.resolve_ty_adt_keys(fdecl.ty);
                    cat.fields.push(CompletionItemRecord {
                        name: fdecl.name.clone(),
                        kind: SymbolKind::Field,
                        ty: ty_str.clone(),
                        signature: None,
                        detail: ty_str,
                        visibility: if fdecl.public {
                            CompletionVisibility::Public
                        } else {
                            CompletionVisibility::Private
                        },
                        symbol: sym_id,
                        location: loc,
                        container: container.clone(),
                        decl_module: adt_mod_path.clone(),
                        has_self: false,
                        is_trait_method: false,
                        is_record_variant: false,
                        adt_key: f_adt_key,
                        elem_adt_key: f_elem_adt_key,
                    });
                }
            } else if adt.kind == AdtKind::Enum {
                for (vi, v) in adt.variants.iter().enumerate() {
                    let sym_id = self.variant_symbols.get(&(adt_ref, vi as u32)).cloned();
                    let rec = sym_id.as_ref().and_then(|id| self.lookup_symbol(id));
                    let detail = rec
                        .map(|r| r.label.clone())
                        .unwrap_or_else(|| format!("{}::{}", adt.name, v.name));
                    let ty_str = rec
                        .map(|r| r.ty.clone())
                        .unwrap_or_else(|| adt.name.clone());
                    cat.variants.push(CompletionItemRecord {
                        name: v.name.clone(),
                        kind: SymbolKind::EnumVariant,
                        ty: ty_str,
                        signature: None,
                        detail,
                        visibility: CompletionVisibility::Public,
                        symbol: sym_id,
                        location: rec.map(|r| r.location.clone()),
                        container: container.clone(),
                        decl_module: adt_mod_path.clone(),
                        has_self: false,
                        is_trait_method: false,
                        is_record_variant: v.shape == crate::items::VariantShape::Record,
                        adt_key: Some(adt_key.clone()),
                        elem_adt_key: None,
                    });
                }
            }

            // Inline methods declared inside `struct` / `enum`.
            for m in &adt.methods {
                if let Some(rec) = self.build_method_completion_record(
                    &m.name,
                    m.fn_ref,
                    m.public,
                    m.has_self,
                    false,
                    &adt_mod_path,
                    container.clone(),
                    None,
                ) {
                    cat.methods.push(rec);
                }
            }

            // For non-generic ADTs, check formal applicability of inherent and trait impls
            // against the concrete ADT type via `match_inherent_impl` and `match_impl_in_env`.
            // Generic ADTs resolve exact impl applicability per receiver in
            // `build_instantiated_adt_members` so specialized impls (e.g. `impl Cell<i32>`)
            // never leak onto incompatible instantiations (e.g. `Cell<bool>`).
            if adt.generics.is_empty() {
                let region_count = adt.region_params as usize;
                let concrete_ty = self.types.intern(TyData::Adt {
                    adt: adt_ref,
                    args: Vec::new(),
                    regions: vec![None; region_count],
                    scope_addrs: vec![ScopeAddrSpec::NATIVE; region_count],
                });
                for imp in &self.items.inherent_impls {
                    let Some(impl_args) =
                        self.items.match_inherent_impl(imp, concrete_ty, self.types)
                    else {
                        continue;
                    };
                    for m in &imp.methods {
                        let m_mod = self.mod_path(m.module);
                        let fdecl = self.items.func(m.fn_ref);
                        let subst = if !impl_args.is_empty()
                            && m.impl_generic_count == impl_args.len()
                            && fdecl.generics.len() >= m.impl_generic_count
                        {
                            Some((impl_args.as_slice(), &[][..]))
                        } else {
                            None
                        };
                        if let Some(rec) = self.build_method_completion_record(
                            &m.name,
                            m.fn_ref,
                            m.public,
                            m.has_self,
                            false,
                            &m_mod,
                            container.clone(),
                            subst,
                        ) {
                            cat.methods.push(rec);
                        }
                    }
                }
                let adt_name = adt.name.clone();
                for imp in &self.items.trait_impls {
                    let Some(impl_args) =
                        self.items
                            .match_impl_in_env(imp, concrete_ty, &[], self.types)
                    else {
                        continue;
                    };
                    let trait_name = self.items.traits[imp.trait_ref.0 as usize].name.clone();
                    let trait_container = Some(format!("impl {trait_name} for {adt_name}"));
                    for (mname, fn_ref) in &imp.methods {
                        let fdecl = self.items.func(*fn_ref);
                        let has_self = fdecl.params.first().is_some_and(|p| p.name == "self");
                        let m_mod = self.mod_path(fdecl.module);
                        let subst =
                            if !impl_args.is_empty() && fdecl.generics.len() >= impl_args.len() {
                                Some((impl_args.as_slice(), &[][..]))
                            } else {
                                None
                            };
                        if let Some(rec) = self.build_method_completion_record(
                            mname,
                            *fn_ref,
                            true,
                            has_self,
                            true,
                            &m_mod,
                            trait_container.clone(),
                            subst,
                        ) {
                            cat.methods.push(rec);
                        }
                    }
                }
            } else {
                // Record generic inherent and trait impl methods separately so
                // formal semantic resolution can locate methods on generic ADTs
                // without affecting instantiation-exact completion filtering.
                let adt_name = adt.name.clone();
                for imp in &self.items.inherent_impls {
                    let target_resolved = resolve_best_effort(self.types, imp.target);
                    if !matches!(
                        self.types.data(target_resolved),
                        TyData::Adt { adt: target_adt, .. } if *target_adt == adt_ref
                    ) {
                        continue;
                    }
                    for m in &imp.methods {
                        let m_mod = self.mod_path(m.module);
                        if let Some(rec) = self.build_method_completion_record(
                            &m.name,
                            m.fn_ref,
                            m.public,
                            m.has_self,
                            false,
                            &m_mod,
                            container.clone(),
                            None,
                        ) {
                            cat.generic_impl_methods.push(rec);
                        }
                    }
                }
                for imp in &self.items.trait_impls {
                    let target_resolved = resolve_best_effort(self.types, imp.target);
                    if !matches!(
                        self.types.data(target_resolved),
                        TyData::Adt { adt: target_adt, .. } if *target_adt == adt_ref
                    ) {
                        continue;
                    }
                    let trait_name = self.items.traits[imp.trait_ref.0 as usize].name.clone();
                    let trait_container = Some(format!("impl {trait_name} for {adt_name}"));
                    for (mname, fn_ref) in &imp.methods {
                        let fdecl = self.items.func(*fn_ref);
                        let has_self = fdecl.params.first().is_some_and(|p| p.name == "self");
                        let m_mod = self.mod_path(fdecl.module);
                        if let Some(rec) = self.build_method_completion_record(
                            mname,
                            *fn_ref,
                            true,
                            has_self,
                            true,
                            &m_mod,
                            trait_container.clone(),
                            None,
                        ) {
                            cat.generic_impl_methods.push(rec);
                        }
                    }
                }
            }

            self.index
                .completion_catalog
                .adt_members
                .insert(adt_key, cat);
        }
    }

    fn push_module_completion_item(
        &self,
        midx: ModIdx,
        mod_path: &str,
        name: &str,
        seen: &mut HashSet<String>,
        out: &mut Vec<CompletionItemRecord>,
    ) {
        if name.is_empty() || !seen.insert(name.to_owned()) {
            return;
        }
        let Some(ms) = self.items.modules.get(midx.0 as usize) else {
            return;
        };
        let Some(&item_ref) = ms.names.get(name) else {
            return;
        };
        let Some(sym_id) = self.symbol_for_item_ref(item_ref) else {
            return;
        };
        let Some(rec) = self.lookup_symbol(&sym_id) else {
            return;
        };
        let (adt_key, elem_adt_key) = match item_ref {
            ItemRef::Fn(fref) => self.resolve_ty_adt_keys(self.items.func(fref).result),
            ItemRef::Adt(aref) => (Some(self.adt_completion_key(aref)), None),
            ItemRef::Const(cref) => self
                .items
                .consts
                .get(cref.0 as usize)
                .and_then(|c| c.ty)
                .map(|ty| self.resolve_ty_adt_keys(ty))
                .unwrap_or((None, None)),
            ItemRef::Foreign(_) | ItemRef::Trait(_) | ItemRef::TypeAlias(_, _) => (None, None),
        };
        let is_pub = ms.publics.contains(name);
        let signature = matches!(
            rec.id.kind,
            SymbolKind::Function | SymbolKind::ForeignFunction | SymbolKind::Method
        )
        .then(|| rec.label.clone());
        let detail = if !rec.label.is_empty() {
            rec.label.clone()
        } else {
            rec.ty.clone()
        };
        out.push(CompletionItemRecord {
            name: name.to_owned(),
            kind: rec.id.kind,
            ty: rec.ty.clone(),
            signature,
            detail,
            visibility: if is_pub {
                CompletionVisibility::Public
            } else {
                CompletionVisibility::Private
            },
            symbol: Some(sym_id),
            location: Some(rec.location.clone()),
            container: rec.container.clone(),
            decl_module: mod_path.to_owned(),
            has_self: false,
            is_trait_method: false,
            is_record_variant: false,
            adt_key,
            elem_adt_key,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn build_method_completion_record(
        &self,
        name: &str,
        fn_ref: FnRef,
        public: bool,
        has_self: bool,
        is_trait_method: bool,
        decl_module: &str,
        container: Option<String>,
        subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
    ) -> Option<CompletionItemRecord> {
        let fdecl = self.items.func(fn_ref);
        let sym_id = self.fn_symbols.get(fn_ref.0 as usize).cloned();
        let loc = sym_id
            .as_ref()
            .and_then(|id| self.lookup_symbol(id))
            .map(|r| r.location.clone());
        let sig = format_fn_signature(self.items, self.types, fdecl, subst);
        let fn_ty = format_fn_type(self.items, self.types, fdecl, subst);
        let (adt_key, elem_adt_key) = self.resolve_ty_adt_keys(fdecl.result);
        Some(CompletionItemRecord {
            name: name.to_owned(),
            kind: SymbolKind::Method,
            ty: fn_ty,
            signature: Some(sig.clone()),
            detail: sig,
            visibility: if public {
                CompletionVisibility::Public
            } else {
                CompletionVisibility::Private
            },
            symbol: sym_id,
            location: loc,
            container,
            decl_module: decl_module.to_owned(),
            has_self,
            is_trait_method,
            is_record_variant: false,
            adt_key,
            elem_adt_key,
        })
    }

    fn intern_static_adt_ty(&mut self, adt: AdtRef, args: &[Ty]) -> Ty {
        let decl = self.items.adt(adt);
        let region_params = decl.region_params as usize;
        let implicit_scope = decl.implicit_scope_param;
        let n_scope_addrs = region_params.max(usize::from(implicit_scope));
        let scope_addrs: Vec<crate::ty::ScopeAddrSpec> = (0..n_scope_addrs)
            .map(|_| self.types.fresh_scope_addr())
            .collect();
        self.types
            .intern_adt_scoped(adt, args.to_vec(), vec![None; region_params], scope_addrs)
    }

    fn resolve_static_host_type_args(
        &mut self,
        given: &[ast::GenericArg],
        expected_n: usize,
        fdecl: &FnDecl<'a>,
    ) -> StaticHostArgs {
        let generic_names: Vec<String> = fdecl.generics.iter().map(|g| g.name.clone()).collect();
        let mut out = Vec::new();
        for g in given {
            match g {
                ast::GenericArg::Type(t) => {
                    let Ok(ty) = crate::items::resolve_type_in_body(
                        t,
                        fdecl.module,
                        &generic_names,
                        &fdecl.region_params,
                        fdecl.self_ty,
                        None,
                        &[],
                        self.items,
                        self.types,
                    ) else {
                        return StaticHostArgs::Invalid;
                    };
                    out.push(ty);
                }
                ast::GenericArg::Scope(_) => {}
                ast::GenericArg::Const(expr) => {
                    if let Some(n) = self.items.eval_const_u32(expr, fdecl.module) {
                        out.push(self.types.intern(TyData::ConstU32(n)));
                    } else if let ast::ExprKind::Name(cname) = &expr.kind
                        && let Some(idx) = generic_names.iter().rposition(|g| g == cname)
                    {
                        out.push(self.types.intern(TyData::ConstParam(idx as u32)));
                    } else {
                        return StaticHostArgs::Invalid;
                    }
                }
                ast::GenericArg::AssociatedBinding(_) => return StaticHostArgs::Invalid,
            }
        }
        if out.is_empty() {
            StaticHostArgs::Omitted
        } else if out.len() != expected_n {
            StaticHostArgs::Invalid
        } else {
            StaticHostArgs::Concrete(out)
        }
    }

    fn build_instantiated_adt_members(
        &mut self,
        self_ty: Option<Ty>,
        adt_ref: AdtRef,
        type_args: &[Ty],
        caller_generics: &[crate::items::GenericInfo],
        static_only: bool,
    ) -> Vec<CompletionItemRecord> {
        let adt = self.items.adt(adt_ref);
        let adt_mod_path = self.mod_path(adt.module);
        let adt_name = adt.name.clone();
        let container = Some(format!("{} {adt_name}", adt_kind_kw(adt.kind)));
        let mut out = Vec::new();
        let subst = (!type_args.is_empty()).then_some((type_args, caller_generics));

        if !static_only
            && adt.kind == AdtKind::Record
            && let Some(v0) = adt.variants.first()
        {
            let user_count = adt.user_field_count(0);
            for (fi, fdecl) in v0.fields[..user_count].iter().enumerate() {
                let sym_id = self.field_symbols.get(&(adt_ref, 0, fi as u32)).cloned();
                let loc = sym_id
                    .as_ref()
                    .and_then(|id| self.lookup_symbol(id))
                    .map(|r| r.location.clone());
                let ty_str = format_ty_with_subst(
                    self.items,
                    self.types,
                    fdecl.ty,
                    &adt.generic_bounds,
                    subst,
                );
                let (f_adt_key, f_elem_adt_key) = self.resolve_ty_adt_keys(fdecl.ty);
                out.push(CompletionItemRecord {
                    name: fdecl.name.clone(),
                    kind: SymbolKind::Field,
                    ty: ty_str.clone(),
                    signature: None,
                    detail: ty_str,
                    visibility: if fdecl.public {
                        CompletionVisibility::Public
                    } else {
                        CompletionVisibility::Private
                    },
                    symbol: sym_id,
                    location: loc,
                    container: container.clone(),
                    decl_module: adt_mod_path.clone(),
                    has_self: false,
                    is_trait_method: false,
                    is_record_variant: false,
                    adt_key: f_adt_key,
                    elem_adt_key: f_elem_adt_key,
                });
            }
        }

        if adt.kind == AdtKind::Enum {
            let adt_key = self.adt_completion_key(adt_ref);
            for (vi, v) in adt.variants.iter().enumerate() {
                let sym_id = self.variant_symbols.get(&(adt_ref, vi as u32)).cloned();
                let rec = sym_id.as_ref().and_then(|id| self.lookup_symbol(id));
                let detail = rec
                    .map(|r| r.label.clone())
                    .unwrap_or_else(|| format!("{adt_name}::{}", v.name));
                let ty_str = rec
                    .map(|r| r.ty.clone())
                    .unwrap_or_else(|| adt_name.clone());
                out.push(CompletionItemRecord {
                    name: v.name.clone(),
                    kind: SymbolKind::EnumVariant,
                    ty: ty_str,
                    signature: None,
                    detail,
                    visibility: CompletionVisibility::Public,
                    symbol: sym_id,
                    location: rec.map(|r| r.location.clone()),
                    container: container.clone(),
                    decl_module: adt_mod_path.clone(),
                    has_self: false,
                    is_trait_method: false,
                    is_record_variant: v.shape == crate::items::VariantShape::Record,
                    adt_key: Some(adt_key.clone()),
                    elem_adt_key: None,
                });
            }
        }

        for m in &adt.methods {
            if static_only == m.has_self {
                continue;
            }
            let fdecl = self.items.func(m.fn_ref);
            let method_subst = if !type_args.is_empty()
                && m.host_generic_count == type_args.len()
                && fdecl.generics.len() >= m.host_generic_count
            {
                Some((type_args, caller_generics))
            } else {
                None
            };
            if let Some(rec) = self.build_method_completion_record(
                &m.name,
                m.fn_ref,
                m.public,
                m.has_self,
                false,
                &adt_mod_path,
                container.clone(),
                method_subst,
            ) {
                out.push(rec);
            }
        }

        // Reuse the formal inherent-impl matcher (`Items::match_inherent_impl`) when a
        // concrete receiver/host type is known, or the formal bare-ADT static rule
        // (`infer/call.rs`) when generic type arguments are omitted on a static host.
        for imp in &self.items.inherent_impls {
            let impl_args = if let Some(concrete_ty) = self_ty {
                let Some(args) = self.items.match_inherent_impl(imp, concrete_ty, self.types)
                else {
                    continue;
                };
                args
            } else if static_only
                && matches!(
                    *self.types.data(imp.target),
                    TyData::Adt { adt: imp_adt, .. } if imp_adt == adt_ref
                )
            {
                Vec::new()
            } else {
                continue;
            };
            for m in &imp.methods {
                if static_only == m.has_self {
                    continue;
                }
                let m_mod = self.mod_path(m.module);
                let fdecl = self.items.func(m.fn_ref);
                let method_subst = if !impl_args.is_empty()
                    && m.impl_generic_count == impl_args.len()
                    && fdecl.generics.len() >= m.impl_generic_count
                {
                    Some((impl_args.as_slice(), caller_generics))
                } else {
                    None
                };
                if let Some(rec) = self.build_method_completion_record(
                    &m.name,
                    m.fn_ref,
                    m.public,
                    m.has_self,
                    false,
                    &m_mod,
                    container.clone(),
                    method_subst,
                ) {
                    out.push(rec);
                }
            }
        }

        // Reuse the formal trait-impl matcher (`Items::match_impl_in_env`) when a concrete
        // type is known, or the formal bare-ADT static trait rule when omitted.
        for imp in &self.items.trait_impls {
            let impl_args = if let Some(concrete_ty) = self_ty {
                let Some(args) =
                    self.items
                        .match_impl_in_env(imp, concrete_ty, caller_generics, self.types)
                else {
                    continue;
                };
                args
            } else if static_only
                && matches!(
                    *self.types.data(imp.target),
                    TyData::Adt { adt: imp_adt, .. } if imp_adt == adt_ref
                )
            {
                Vec::new()
            } else {
                continue;
            };
            let trait_name = self.items.traits[imp.trait_ref.0 as usize].name.clone();
            let trait_container = Some(format!("impl {trait_name} for {adt_name}"));
            for (mname, fn_ref) in &imp.methods {
                let fdecl = self.items.func(*fn_ref);
                let has_self = fdecl.params.first().is_some_and(|p| p.name == "self");
                if static_only == has_self {
                    continue;
                }
                let m_mod = self.mod_path(fdecl.module);
                let method_subst =
                    if !impl_args.is_empty() && fdecl.generics.len() >= impl_args.len() {
                        Some((impl_args.as_slice(), caller_generics))
                    } else {
                        None
                    };
                if let Some(rec) = self.build_method_completion_record(
                    mname,
                    *fn_ref,
                    true,
                    has_self,
                    true,
                    &m_mod,
                    trait_container.clone(),
                    method_subst,
                ) {
                    out.push(rec);
                }
            }
        }

        out
    }

    fn collect_fn_ast_member_sites(&mut self, fdecl: &FnDecl<'a>) {
        match &fdecl.ast.body {
            ast::FunctionBody::Block(b) => self.collect_block_member_sites(fdecl, b),
            ast::FunctionBody::Expression(e) => self.collect_expr_member_sites(fdecl, e),
            ast::FunctionBody::Declaration => {}
        }
    }

    fn collect_block_member_sites(&mut self, fdecl: &FnDecl<'a>, block: &ast::Block) {
        for stmt in &block.statements {
            self.collect_stmt_member_sites(fdecl, stmt);
        }
        if let Some(tail) = &block.tail {
            self.collect_expr_member_sites(fdecl, tail);
        }
    }

    fn collect_stmt_member_sites(&mut self, fdecl: &FnDecl<'a>, stmt: &ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Binding { value, .. } => self.collect_expr_member_sites(fdecl, value),
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                self.collect_expr_member_sites(fdecl, target);
                self.collect_expr_member_sites(fdecl, value);
            }
            ast::StmtKind::Discard(expr) | ast::StmtKind::Expression { expr, .. } => {
                self.collect_expr_member_sites(fdecl, expr);
            }
            ast::StmtKind::Defer(block) => self.collect_block_member_sites(fdecl, block),
            ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        }
    }

    fn local_ty_at(&self, name: &str, offset: usize) -> Option<Ty> {
        let mut best: Option<(u32, usize, Ty)> = None;
        for (n, scope_span, avail, depth, ty) in &self.active_local_ty_scopes {
            if n == name && span_contains_inclusive(*scope_span, offset) && *avail <= offset {
                let take = best.is_none_or(|(bd, ba, _)| (*depth, *avail) > (bd, ba));
                if take {
                    best = Some((*depth, *avail, *ty));
                }
            }
        }
        best.map(|(_, _, ty)| ty)
    }

    fn has_local_at(&self, name: &str, offset: usize) -> bool {
        self.local_ty_at(name, offset).is_some()
    }

    fn peel_receiver_ty(&self, mut ty: Ty) -> Ty {
        for _ in 0..8 {
            let shallow = self.types.shallow(ty);
            match self.types.data(shallow) {
                TyData::Ref { pointee, .. }
                | TyData::ScopePtr { pointee, .. }
                | TyData::RawPtr { pointee, .. } => {
                    ty = *pointee;
                }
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
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => return shallow,
            }
        }
        self.types.shallow(ty)
    }

    fn resolve_member_completion_target(
        &mut self,
        fdecl: &FnDecl<'a>,
        object: &ast::Expr,
    ) -> Option<MemberCompletionTarget> {
        let midx = fdecl.module;
        let (host_expr, explicit_type_args) =
            if let ast::ExprKind::TypeApply { callee, arguments } = &object.kind {
                (callee.as_ref(), Some(arguments.as_slice()))
            } else {
                (object, None)
            };
        let mut obj_path = Vec::new();
        extract_expr_path(host_expr, &mut obj_path);

        // 1. Module qualifier (`model.`, `model.re()`) when not shadowed by a local variable.
        if explicit_type_args.is_none()
            && obj_path.len() == 1
            && !self.has_local_at(&obj_path[0], object.span.start)
            && let Some(&target_midx) = self
                .items
                .modules
                .get(midx.0 as usize)
                .and_then(|ms| ms.imports.get(&obj_path[0]))
        {
            return Some(MemberCompletionTarget::Module {
                target_module_path: self.mod_path(target_midx),
            });
        }

        // 2. Static type / enum qualifier (`Color.`, `Part.`, `Cell.<i32>.`, `Cell.`, `Self.`).
        if !obj_path.is_empty() && !self.has_local_at(&obj_path[0], object.span.start) {
            if obj_path.as_slice() == ["Self"]
                && explicit_type_args.is_none()
                && let Some(st) = fdecl.self_ty
                && let TyData::Adt { adt, args, .. } =
                    self.types.data(self.types.shallow(st)).clone()
            {
                let adt_key = self.adt_completion_key(adt);
                let instantiated = (!args.is_empty() || !self.items.adt(adt).generics.is_empty())
                    .then(|| {
                        self.build_instantiated_adt_members(
                            Some(st),
                            adt,
                            &args,
                            &fdecl.generics,
                            true,
                        )
                    });
                return Some(MemberCompletionTarget::StaticAdt {
                    adt_key,
                    instantiated,
                });
            }
            if explicit_type_args.is_none()
                && let Some(crate::items::ItemRef::TypeAlias(ta_mod, ta_idx)) =
                    self.items.lookup_item(midx, &obj_path)
            {
                let target_ty =
                    self.items.modules[ta_mod.0 as usize].type_aliases[ta_idx as usize].1;
                if let TyData::Adt { adt, args, .. } =
                    self.types.data(self.types.shallow(target_ty)).clone()
                {
                    let adt_key = self.adt_completion_key(adt);
                    let instantiated =
                        (!args.is_empty() || !self.items.adt(adt).generics.is_empty()).then(|| {
                            self.build_instantiated_adt_members(
                                Some(target_ty),
                                adt,
                                &args,
                                &fdecl.generics,
                                true,
                            )
                        });
                    return Some(MemberCompletionTarget::StaticAdt {
                        adt_key,
                        instantiated,
                    });
                }
            }
            if let Some(adt) = self.items.resolve_adt_of(midx, &obj_path, self.types) {
                let adt_key = self.adt_completion_key(adt);
                let expected_host_n = self.items.adt(adt).generics.len();
                let instantiated = if let Some(given) = explicit_type_args {
                    match self.resolve_static_host_type_args(given, expected_host_n, fdecl) {
                        StaticHostArgs::Concrete(host_args) => {
                            let host_ty = self.intern_static_adt_ty(adt, &host_args);
                            Some(self.build_instantiated_adt_members(
                                Some(host_ty),
                                adt,
                                &host_args,
                                &fdecl.generics,
                                true,
                            ))
                        }
                        StaticHostArgs::Omitted => (expected_host_n > 0).then(|| {
                            self.build_instantiated_adt_members(
                                None,
                                adt,
                                &[],
                                &fdecl.generics,
                                true,
                            )
                        }),
                        StaticHostArgs::Invalid => Some(Vec::new()),
                    }
                } else if expected_host_n > 0 {
                    Some(self.build_instantiated_adt_members(None, adt, &[], &fdecl.generics, true))
                } else {
                    None
                };
                return Some(MemberCompletionTarget::StaticAdt {
                    adt_key,
                    instantiated,
                });
            }
        }

        // 3. Value receiver (`p.`, `p.va`, `p.re()`, `make().`, `box_i32.`).
        let raw_ty = self
            .active_expr_tys
            .get(&object.span)
            .copied()
            .or_else(|| {
                if let ast::ExprKind::Name(n) = &object.kind {
                    self.local_ty_at(n, object.span.start)
                } else {
                    None
                }
            })?;
        let peeled = self.peel_receiver_ty(raw_ty);
        match self.types.data(peeled).clone() {
            TyData::Adt { adt, args, .. } => {
                let adt_key = self.adt_completion_key(adt);
                let instantiated = (!args.is_empty() || !self.items.adt(adt).generics.is_empty())
                    .then(|| {
                        self.build_instantiated_adt_members(
                            Some(peeled),
                            adt,
                            &args,
                            &fdecl.generics,
                            false,
                        )
                    });
                Some(MemberCompletionTarget::ValueAdt {
                    adt_key,
                    instantiated,
                })
            }
            TyData::Tuple(elems) => {
                let elem_tys = elems
                    .iter()
                    .map(|&t| format_ty(self.items, self.types, t, &fdecl.generics))
                    .collect();
                Some(MemberCompletionTarget::Tuple { elem_tys })
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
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
            | TyData::Error => None,
        }
    }

    fn collect_expr_member_sites(&mut self, fdecl: &FnDecl<'a>, expr: &ast::Expr) {
        self.collect_expr_member_sites_ctx(fdecl, expr, false);
    }

    fn collect_expr_member_sites_ctx(
        &mut self,
        fdecl: &FnDecl<'a>,
        expr: &ast::Expr,
        in_call_callee: bool,
    ) {
        match &expr.kind {
            ast::ExprKind::Member { object, .. } => {
                self.collect_expr_member_sites(fdecl, object);
                let dot_span = self
                    .name_spans(expr.span.file)
                    .and_then(|ns| ns.member_dots.get(&expr.span).copied());
                let member_span = self
                    .name_spans(expr.span.file)
                    .and_then(|ns| ns.member_names.get(&expr.span).copied());
                if let Some(dot_span) = dot_span
                    && self.active_frag.is_some()
                {
                    let target = self
                        .resolve_member_completion_target(fdecl, object)
                        .unwrap_or(MemberCompletionTarget::Unresolved);
                    if let Some(frag) = self.active_frag.as_mut() {
                        frag.completion.member_sites.push(MemberAccessSite {
                            expr_span: expr.span,
                            object_span: object.span,
                            dot_span,
                            member_span,
                            is_call: in_call_callee,
                            target,
                        });
                    }
                }
            }
            ast::ExprKind::Block { block, .. }
            | ast::ExprKind::Unsafe(block)
            | ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::SerialBlock { body: block, .. }
            | ast::ExprKind::Merge { body: block, .. }
            | ast::ExprKind::Loop { body: block, .. }
            | ast::ExprKind::MetaBlock { block, .. } => {
                self.collect_block_member_sites(fdecl, block);
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                        self.collect_expr_member_sites(fdecl, e);
                    }
                }
                self.collect_block_member_sites(fdecl, then_body);
                if let Some(eb) = else_body {
                    self.collect_expr_member_sites(fdecl, eb);
                }
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                match condition.as_ref() {
                    ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                        self.collect_expr_member_sites(fdecl, e);
                    }
                }
                self.collect_block_member_sites(fdecl, body);
            }
            ast::ExprKind::For { iterable, body, .. } => {
                self.collect_expr_member_sites(fdecl, iterable);
                self.collect_block_member_sites(fdecl, body);
            }
            ast::ExprKind::Match { value, arms } => {
                self.collect_expr_member_sites(fdecl, value);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.collect_expr_member_sites(fdecl, g);
                    }
                    self.collect_expr_member_sites(fdecl, &arm.body);
                }
            }
            ast::ExprKind::Closure { body, .. } => {
                self.collect_expr_member_sites(fdecl, body);
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.collect_expr_member_sites_ctx(fdecl, callee, true);
                for a in arguments {
                    self.collect_expr_member_sites(fdecl, &a.value);
                }
            }
            ast::ExprKind::TypeApply { callee, .. } => {
                self.collect_expr_member_sites_ctx(fdecl, callee, in_call_callee);
            }
            ast::ExprKind::Ascribed { value, .. } => {
                self.collect_expr_member_sites(fdecl, value);
            }
            ast::ExprKind::Record { ty, base, fields } => {
                if let Some(t) = ty {
                    self.collect_expr_member_sites(fdecl, t);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.collect_expr_member_sites(fdecl, v);
                    }
                }
                if let Some(b) = base {
                    self.collect_expr_member_sites(fdecl, b);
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
                self.collect_expr_member_sites(fdecl, left);
                self.collect_expr_member_sites(fdecl, right);
            }
            ast::ExprKind::Not { expr: operand }
            | ast::ExprKind::Neg { expr: operand }
            | ast::ExprKind::Borrow { expr: operand, .. }
            | ast::ExprKind::AddrOf { expr: operand, .. }
            | ast::ExprKind::Deref { expr: operand }
            | ast::ExprKind::Place { expr: operand, .. }
            | ast::ExprKind::Propagate { expr: operand }
            | ast::ExprKind::NumericCast { expr: operand, .. }
            | ast::ExprKind::Group(operand)
            | ast::ExprKind::MetaEval(operand)
            | ast::ExprKind::MetaSplice(operand) => {
                self.collect_expr_member_sites(fdecl, operand);
            }
            ast::ExprKind::OptionalChain {
                expr: base,
                postfix,
            } => {
                self.collect_expr_member_sites(fdecl, base);
                for step in postfix {
                    match step {
                        ast::ChainStep::Index { index, .. } => {
                            self.collect_expr_member_sites(fdecl, index);
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.collect_expr_member_sites(fdecl, s);
                            }
                            if let Some(e) = end {
                                self.collect_expr_member_sites(fdecl, e);
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.collect_expr_member_sites(fdecl, &a.value);
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::NumericCast { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {}
                    }
                }
            }
            ast::ExprKind::Go { body, .. } => match body {
                ast::GoBody::Expr(e) => self.collect_expr_member_sites(fdecl, e),
                ast::GoBody::Block(b) => self.collect_block_member_sites(fdecl, b),
            },
            ast::ExprKind::Tuple(elems) | ast::ExprKind::Array(elems) => {
                for e in elems {
                    self.collect_expr_member_sites(fdecl, e);
                }
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                self.collect_expr_member_sites(fdecl, value);
                self.collect_expr_member_sites(fdecl, length);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                self.collect_expr_member_sites(fdecl, object);
                if let Some(s) = start {
                    self.collect_expr_member_sites(fdecl, s);
                }
                if let Some(e) = end {
                    self.collect_expr_member_sites(fdecl, e);
                }
            }
            ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
                if let Some(e) = opt {
                    self.collect_expr_member_sites(fdecl, e);
                }
            }
            ast::ExprKind::Select { arms } => {
                for arm in arms {
                    self.collect_expr_member_sites(fdecl, &arm.candidate);
                    self.collect_expr_member_sites(fdecl, &arm.handler);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    fn finish(mut self) -> SemanticIndex {
        for v in self.index.top_decls_by_file.values_mut() {
            v.sort_by_key(|(sp, _)| (sp.start, sp.end));
            v.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        }
        for v in self.index.top_refs_by_file.values_mut() {
            v.sort_by_key(|r| (r.origin_span.start, r.origin_span.end));
        }
        for v in self.index.fn_fragments_by_file.values_mut() {
            v.sort_by_key(|f| (f.fn_span.start, f.fn_span.end));
        }
        self.index
    }
}

fn extract_captured_symbol(
    expr: &Expr,
    local_symbols: &[Option<SymbolId>],
    capture_symbols: &[Option<SymbolId>],
) -> Option<SymbolId> {
    match &expr.kind {
        ExprKind::Local(lid) => local_symbols.get(lid.0 as usize).cloned().flatten(),
        ExprKind::Capture(idx) => capture_symbols.get(*idx as usize).cloned().flatten(),
        ExprKind::Borrow { place, .. }
        | ExprKind::AddrOf { place, .. }
        | ExprKind::Deref(place) => extract_captured_symbol(place, local_symbols, capture_symbols),
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::UnsizeDyn { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::PtrCast { .. }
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
        | ExprKind::ArrayRepeat(_)
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Block(_)
        | ExprKind::LabeledBlock(_)
        | ExprKind::Loop(_)
        | ExprKind::While { .. }
        | ExprKind::Break(_, _)
        | ExprKind::Continue(_)
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. }
        | ExprKind::Trap => None,
    }
}

enum StaticHostArgs {
    Concrete(Vec<Ty>),
    Omitted,
    Invalid,
}

fn extract_expr_path(expr: &ast::Expr, out: &mut Vec<String>) {
    if let ast::ExprKind::Name(n) = &expr.kind {
        out.push(n.clone());
    } else if let ast::ExprKind::Member { object, member } = &expr.kind {
        extract_expr_path(object, out);
        match member {
            ast::MemberName::Name(n) | ast::MemberName::Constrained { name: n, .. } => {
                out.push(n.clone());
            }
            ast::MemberName::TupleIndex(_) => {}
        }
    } else if let ast::ExprKind::TypeApply { callee, .. } = &expr.kind {
        extract_expr_path(callee, out);
    }
}

fn adt_kind_kw(kind: AdtKind) -> &'static str {
    match kind {
        AdtKind::Enum => "enum",
        AdtKind::Record => "struct",
    }
}

fn bare_name(qualified: &str) -> &str {
    qualified
        .rsplit("::")
        .next()
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or(qualified)
}

fn format_generic_names(names: &[String]) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!("<{}>", names.join(", "))
    }
}

fn build_fn_instantiation(
    items: &Items<'_>,
    types: &Types,
    callee: &FnDecl<'_>,
    type_args: &[Ty],
    caller_generics: &[crate::items::GenericInfo],
) -> Option<GenericInstantiation> {
    if type_args.is_empty() {
        return None;
    }
    let param_names: Vec<String> = callee
        .generics
        .iter()
        .take(type_args.len())
        .map(|g| g.name.clone())
        .collect();
    if param_names.len() != type_args.len() {
        return None;
    }
    let formatted_args: Vec<String> = type_args
        .iter()
        .map(|t| format_ty(items, types, *t, caller_generics))
        .collect();
    Some(GenericInstantiation {
        param_names,
        type_args: formatted_args,
    })
}

fn build_adt_instantiation(
    items: &Items<'_>,
    types: &Types,
    adt: &AdtDecl,
    type_args: &[Ty],
    caller_generics: &[crate::items::GenericInfo],
) -> Option<GenericInstantiation> {
    if type_args.is_empty() || adt.generics.len() < type_args.len() {
        return None;
    }
    let param_names: Vec<String> = adt.generics.iter().take(type_args.len()).cloned().collect();
    let formatted_args: Vec<String> = type_args
        .iter()
        .map(|t| format_ty(items, types, *t, caller_generics))
        .collect();
    Some(GenericInstantiation {
        param_names,
        type_args: formatted_args,
    })
}

fn format_fn_signature(
    items: &Items<'_>,
    types: &Types,
    fdecl: &FnDecl<'_>,
    subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
) -> String {
    let bare = &fdecl.ast.name;
    let gen_str = if subst.is_none() && fdecl.explicit_generic_count > 0 {
        let names: Vec<&str> = fdecl
            .generics
            .iter()
            .take(fdecl.explicit_generic_count)
            .map(|g| g.name.as_str())
            .collect();
        format!("<{}>", names.join(", "))
    } else if let Some((args, caller_gens)) = subst
        && !args.is_empty()
    {
        let strs: Vec<String> = args
            .iter()
            .map(|t| format_ty(items, types, *t, caller_gens))
            .collect();
        format!("<{}>", strs.join(", "))
    } else {
        String::new()
    };
    let params: Vec<String> = fdecl
        .params
        .iter()
        .map(|p| {
            let ty_s = format_ty_with_subst(items, types, p.ty, &fdecl.generics, subst);
            if p.name == "self" {
                format!("self: {ty_s}")
            } else if p.mutable {
                format!("var {}: {ty_s}", p.name)
            } else {
                format!("{}: {ty_s}", p.name)
            }
        })
        .collect();
    let res_s = format_ty_with_subst(items, types, fdecl.result, &fdecl.generics, subst);
    format!("fn {bare}{gen_str}({}) -> {res_s}", params.join(", "))
}

fn format_fn_type(
    items: &Items<'_>,
    types: &Types,
    fdecl: &FnDecl<'_>,
    subst: Option<(&[Ty], &[crate::items::GenericInfo])>,
) -> String {
    let params: Vec<String> = fdecl
        .params
        .iter()
        .map(|p| format_ty_with_subst(items, types, p.ty, &fdecl.generics, subst))
        .collect();
    let res_s = format_ty_with_subst(items, types, fdecl.result, &fdecl.generics, subst);
    format!("fn({}) -> {res_s}", params.join(", "))
}

fn format_ty_with_subst(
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

fn resolve_best_effort(types: &Types, ty: Ty) -> Ty {
    types.shallow(ty)
}

fn ty_contains_error(types: &Types, ty: Ty) -> bool {
    let r = resolve_best_effort(types, ty);
    matches!(types.data(r), TyData::Error)
}

pub(crate) fn format_ty(
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    generics: &[crate::items::GenericInfo],
) -> String {
    format_ty_depth(items, types, ty, generics, None, 0)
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

fn closure_kind_sigil(kind: ClosureKind) -> &'static str {
    match kind {
        ClosureKind::Fn => "^",
        ClosureKind::FnMut => "~",
        ClosureKind::FnOnce => "",
    }
}

fn is_empty_span(sp: Span) -> bool {
    sp.start == sp.end
}

fn span_len(sp: Span) -> usize {
    sp.end.saturating_sub(sp.start)
}

fn span_contains(sp: Span, offset: usize) -> bool {
    sp.start <= offset && offset < sp.end
}

pub(crate) fn span_contains_inclusive(sp: Span, offset: usize) -> bool {
    sp.start <= offset && offset <= sp.end
}

fn strip_formal_type_wrappers(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        let prev = s;
        if let Some(inner) = s.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
            s = inner.trim();
        }
        s = s
            .trim_start_matches(['&', '*'])
            .trim()
            .trim_start_matches("mut ")
            .trim_start_matches("const ")
            .trim_start_matches("var ")
            .trim();
        s = s.trim_end_matches(['^', '~', '&', '?', '!']).trim();
        if let Some(at) = s.find('@') {
            s = s[..at].trim();
        }
        if let Some(lt) = s.find('<') {
            s = s[..lt].trim();
        }
        if s == prev {
            break;
        }
    }
    s
}

fn extract_fn_type_return(fn_ty: &str) -> Option<&str> {
    let rest = fn_ty.trim().strip_prefix("fn")?;
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut close_idx = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let after = rest.get(close_idx? + 1..)?.trim();
    after.strip_prefix("->").map(str::trim)
}
