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
use zil_ir::body::{AdtKind, ClosureKind, FloatTy, IntTy, ScopeAddr};
use zil_syntax::ast;

use crate::items::{AdtDecl, FnDecl, ItemRef, Items, ModIdx};
use crate::thir::{Expr, ExprKind, FnRef, LocalId, Pat, PatKind, Stmt, ThirFn};
use crate::ty::{AdtRef, OpaqueKind, ScopeAddrSpec, TraitRef, Ty, TyData, Types};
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

#[derive(Clone, Debug)]
struct ReferenceEntry {
    origin_span: Span,
    target: SymbolId,
    ty: String,
    signature: Option<String>,
    instantiation: Option<GenericInstantiation>,
    is_error: bool,
}

#[derive(Clone, Debug)]
struct TypedSpanEntry {
    span: Span,
    ty: String,
    signature: Option<String>,
    instantiation: Option<GenericInstantiation>,
    is_error: bool,
}

/// Immutable per-function semantic fragment enabling O(dirty functions) incremental
/// updates of [`SemanticIndex`] without re-inferring or re-walking unchanged functions (E7.6).
#[derive(Clone, Debug)]
struct FnSemanticFragment {
    file_id: FileId,
    fn_span: Span,
    runtime_ast_fp: Fingerprint,
    fn_text_fp: Fingerprint,
    had_error: bool,
    local_symbols: BTreeMap<SymbolId, SymbolRecord>,
    decls: Vec<(Span, SymbolId)>,
    refs: Vec<ReferenceEntry>,
    types: Vec<TypedSpanEntry>,
}

impl FnSemanticFragment {
    fn new(
        file_id: FileId,
        fn_span: Span,
        runtime_ast_fp: Fingerprint,
        fn_text_fp: Fingerprint,
        had_error: bool,
    ) -> Self {
        Self {
            file_id,
            fn_span,
            runtime_ast_fp,
            fn_text_fp,
            had_error,
            local_symbols: BTreeMap::new(),
            decls: Vec::new(),
            refs: Vec::new(),
            types: Vec::new(),
        }
    }

    fn finalize(&mut self) {
        self.decls.sort_by_key(|(sp, _)| (sp.start, sp.end));
        self.decls.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        self.refs
            .sort_by_key(|r| (r.origin_span.start, r.origin_span.end));
        self.types.sort_by_key(|t| (t.span.start, t.span.end));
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
        Self {
            file_id: new_file,
            fn_span: new_fn_span,
            runtime_ast_fp: self.runtime_ast_fp,
            fn_text_fp: self.fn_text_fp,
            had_error: self.had_error,
            local_symbols,
            decls,
            refs,
            types,
        }
    }
}

fn shift_span(sp: Span, old_file: FileId, new_file: FileId, delta: isize) -> Span {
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
/// `definition_at`, `type_at`, and `hover_at` queries without recompilation.
#[derive(Clone, Debug, Default)]
pub struct SemanticIndex {
    top_symbols: BTreeMap<SymbolId, SymbolRecord>,
    top_decls_by_file: BTreeMap<FileId, Vec<(Span, SymbolId)>>,
    top_refs_by_file: BTreeMap<FileId, Vec<ReferenceEntry>>,
    fn_fragments: BTreeMap<String, Arc<FnSemanticFragment>>,
    fn_fragments_by_file: BTreeMap<FileId, Vec<Arc<FnSemanticFragment>>>,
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

    pub fn symbol_count(&self) -> usize {
        self.top_symbols.len()
            + self
                .fn_fragments
                .values()
                .map(|f| f.local_symbols.len())
                .sum::<usize>()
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

    /// Resolves the definition at `(file, byte_offset)`.
    pub fn definition_at(&self, file: FileId, byte_offset: usize) -> Option<DefinitionResult> {
        let frags = self.frags_at(file, byte_offset);
        if let Some(entry) = best_tightest_across(
            self.top_refs_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.refs.as_slice(),
            |r| r.origin_span,
            byte_offset,
        ) && let Some(sym) = self.lookup_symbol_with_frags(&entry.target, &frags)
        {
            return Some(DefinitionResult {
                origin_span: entry.origin_span,
                symbol: sym.id.clone(),
                target: sym.location.clone(),
                instantiation: entry.instantiation.clone(),
            });
        }
        if let Some((span, sym_id)) = best_tightest_across(
            self.top_decls_by_file.get(&file).map(Vec::as_slice),
            &frags,
            |f| f.decls.as_slice(),
            |(sp, _)| *sp,
            byte_offset,
        ) && let Some(sym) = self.lookup_symbol_with_frags(sym_id, &frags)
        {
            return Some(DefinitionResult {
                origin_span: *span,
                symbol: sym.id.clone(),
                target: sym.location.clone(),
                instantiation: None,
            });
        }
        None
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
/// exact reachable function-instance budget semantics (`limits.instances`, E7.7).
pub fn build_semantic_index_incremental(
    modules: &[SemanticModuleInput<'_>],
    limits: Limits,
    prev_index: Option<&SemanticIndex>,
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
    let fn_keys = compute_unique_fn_keys(&collected);
    let fn_ast_fps = compute_fn_ast_fps(&sem_modules, &collected);
    let fn_text_fps = compute_fn_text_fps(&sem_modules, &collected);

    // Only reuse cached fragments when item collection succeeded cleanly,
    // module/signature fingerprint matches, and the instance budget is not tight
    // (tight budgets require full THIR availability for exact reachable-instance counting).
    let tight_budget = limits.instances <= collected.fns.len().saturating_mul(4).saturating_add(64);
    let can_reuse_prev = diags.is_empty()
        && !tight_budget
        && prev_index.is_some_and(|p| p.program_sigs_fp == program_sigs_fp);

    let mut reused_frags: Vec<Option<Arc<FnSemanticFragment>>> = vec![None; collected.fns.len()];
    if can_reuse_prev && let Some(prev) = prev_index {
        for (i, fdecl) in collected.fns.iter().enumerate() {
            if is_ct_flags[i] {
                continue;
            }
            if let Some(key) = &fn_keys[i]
                && let Some(pf) = prev.fn_fragments.get(key)
                && !pf.had_error
                && pf.runtime_ast_fp == fn_ast_fps[i]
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

    let mut thir_fns: Vec<Option<Rc<ThirFn>>> = vec![None; collected.fns.len()];
    let mut fn_had_error: Vec<bool> = vec![false; collected.fns.len()];
    let mut tolerant_inferred_fns = 0usize;
    let mut empty_ct: [Option<Rc<ThirFn>>; 0] = [];
    for (i, &is_ct) in is_ct_flags.iter().enumerate() {
        if is_ct {
            check_cancel(cancel)?;
            let before = diags.len();
            tolerant_inferred_fns += 1;
            thir_fns[i] = infer::infer_fn_tolerant(
                &collected,
                &mut types,
                &mut diags,
                &mut empty_ct,
                None,
                limits,
                FnRef(i as u32),
            )
            .map(Rc::new);
            fn_had_error[i] = diags.len() > before;
        }
    }
    for (i, &is_ct) in is_ct_flags.iter().enumerate() {
        if !is_ct && reused_frags[i].is_none() {
            check_cancel(cancel)?;
            let before = diags.len();
            tolerant_inferred_fns += 1;
            thir_fns[i] = infer::infer_fn_tolerant(
                &collected,
                &mut types,
                &mut diags,
                &mut thir_fns,
                None,
                limits,
                FnRef(i as u32),
            )
            .map(Rc::new);
            fn_had_error[i] = diags.len() > before;
        }
    }
    check_cancel(cancel)?;

    // Exact reachable monomorphic function-instance budget enforcement (E7.7),
    // matching `build::Mono` across non-generic roots, generic instantiations,
    // concrete trait impl dispatch, and closure function instances.
    check_instance_budget(
        &collected,
        &mut types,
        &thir_fns,
        &is_ct_flags,
        limits,
        cancel,
    )?;

    let mut builder = IndexBuilder::new(
        &sem_modules,
        &collected,
        &types,
        &thir_fns,
        program_sigs_fp,
        fn_keys,
        fn_ast_fps,
        fn_text_fps,
        fn_had_error,
        reused_frags,
    );
    builder.collect_all_declarations(cancel)?;
    builder.collect_top_references(cancel)?;
    builder.collect_fn_fragments(cancel)?;

    let mut index = builder.finish();
    index.tolerant_inferred_fns = tolerant_inferred_fns;
    index.is_type_clean = diags.is_empty();
    index.diagnostics = diags;
    Ok(index)
}

/// Builds or incrementally updates a [`SemanticIndex`] directly from already-collected
/// [`Items`], [`Types`], and freshly inferred [`ThirFn`]s without repeating item
/// collection or type inference (E7.4 / E7.6).
///
/// For any function whose `thir_fns[i]` is `None` (e.g. a function reused by
/// incremental lowering), reuses its [`FnSemanticFragment`] from `prev_index`
/// in O(1) (with span shifting if its byte offset changed). Returns `Ok(None)`
/// fail-closed if any function lacks both a fresh `ThirFn` and a valid reusable
/// fragment.
pub(crate) fn build_semantic_index_from_parts<'a>(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'a>,
    types: &Types,
    thir_fns: &[Option<Rc<ThirFn>>],
    reused_roots: Option<&[bool]>,
    prev_index: Option<&SemanticIndex>,
    cancel: Option<&CancellationToken>,
) -> Result<Option<SemanticIndex>, Vec<Diagnostic>> {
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
    let program_sigs_fp = compute_program_sigs_fp(modules, items, &is_ct_flags);
    let fn_keys = compute_unique_fn_keys(items);
    let fn_ast_fps = compute_fn_ast_fps(modules, items);
    let fn_text_fps = compute_fn_text_fps(modules, items);
    let sigs_match = prev_index.is_some_and(|p| p.program_sigs_fp == program_sigs_fp);

    let mut reused_frags: Vec<Option<Arc<FnSemanticFragment>>> = vec![None; items.fns.len()];
    for (i, fdecl) in items.fns.iter().enumerate() {
        if thir_fns.get(i).and_then(|o| o.as_ref()).is_some() {
            continue;
        }
        let is_reused_root = reused_roots
            .and_then(|r| r.get(i).copied())
            .unwrap_or(false);
        let Some(prev) = prev_index else {
            return Ok(None);
        };
        let Some(key) = &fn_keys[i] else {
            return Ok(None);
        };
        let Some(pf) = prev.fn_fragments.get(key) else {
            return Ok(None);
        };
        if pf.had_error || pf.fn_text_fp != fn_text_fps[i] {
            return Ok(None);
        }
        if !is_reused_root && !(sigs_match && pf.runtime_ast_fp == fn_ast_fps[i]) {
            return Ok(None);
        }
        let span = fdecl.ast.span;
        let frag = if pf.file_id == span.file && pf.fn_span.start == span.start {
            Arc::clone(pf)
        } else {
            Arc::new(pf.shifted(span.file, span))
        };
        reused_frags[i] = Some(frag);
    }

    let fn_had_error = vec![false; items.fns.len()];
    let mut builder = IndexBuilder::new(
        modules,
        items,
        types,
        thir_fns,
        program_sigs_fp,
        fn_keys,
        fn_ast_fps,
        fn_text_fps,
        fn_had_error,
        reused_frags,
    );
    builder.collect_all_declarations(cancel)?;
    builder.collect_top_references(cancel)?;
    builder.collect_fn_fragments(cancel)?;
    let mut index = builder.finish();
    index.is_type_clean = true;
    Ok(Some(index))
}

fn check_cancel(cancel: Option<&CancellationToken>) -> Result<(), Vec<Diagnostic>> {
    if let Some(tok) = cancel {
        tok.check(Phase::Types).map_err(|d| vec![d])
    } else {
        Ok(())
    }
}

/// Checks reachable monomorphic function-instance budget against `limits.instances`
/// using the same instantiation rules as `build::Mono`, without running Layer-1
/// IR lowering or safety verification (E7.7).
fn check_instance_budget(
    items: &Items<'_>,
    types: &mut Types,
    thir_fns: &[Option<Rc<ThirFn>>],
    is_ct_flags: &[bool],
    limits: Limits,
    cancel: Option<&CancellationToken>,
) -> Result<(), Vec<Diagnostic>> {
    let mut seen_fns: HashSet<(FnRef, Vec<Ty>)> = HashSet::new();
    let mut seen_closure_fns: HashSet<(FnRef, Vec<Ty>, u32)> = HashSet::new();
    let mut queue: VecDeque<(FnRef, Vec<Ty>)> = VecDeque::new();
    let mut total_instances = 0usize;

    for (i, f) in items.fns.iter().enumerate() {
        if f.generics.is_empty() && !is_ct_flags[i] {
            let fref = FnRef(i as u32);
            if seen_fns.insert((fref, Vec::new())) {
                total_instances += 1;
                if total_instances > limits.instances {
                    return Err(vec![Diagnostic::limit(
                        Phase::Types,
                        "too many function instances",
                        Some(f.ast.span),
                    )]);
                }
                queue.push_back((fref, Vec::new()));
            }
        }
    }

    while let Some((fref, subst_args)) = queue.pop_front() {
        check_cancel(cancel)?;
        let Some(thir) = thir_fns.get(fref.0 as usize).and_then(|o| o.as_deref()) else {
            continue;
        };
        let mut visited_closures: HashSet<u32> = HashSet::new();
        walk_budget_expr(
            items,
            types,
            thir,
            fref,
            &subst_args,
            &thir.body,
            limits,
            &mut seen_fns,
            &mut seen_closure_fns,
            &mut visited_closures,
            &mut queue,
            &mut total_instances,
            cancel,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_budget_fn(
    items: &Items<'_>,
    types: &mut Types,
    callee: FnRef,
    raw_args: &[Ty],
    caller_subst: &[Ty],
    limits: Limits,
    span: Span,
    seen_fns: &mut HashSet<(FnRef, Vec<Ty>)>,
    queue: &mut VecDeque<(FnRef, Vec<Ty>)>,
    total_instances: &mut usize,
) -> Result<(), Vec<Diagnostic>> {
    let mut inst_args: Vec<Ty> = raw_args
        .iter()
        .map(|&t| {
            let s = if caller_subst.is_empty() {
                t
            } else {
                types.subst(t, caller_subst)
            };
            items.normalize_ty(s, types)
        })
        .collect();
    if inst_args.iter().any(|&t| ty_is_open_or_err(types, t, 0)) {
        return Ok(());
    }
    let decl_region_count = items.func(callee).region_params.len() as u32;
    if limits.share_generics && !inst_args.is_empty() {
        inst_args = types.canonicalize_regions_for_sharing(&inst_args, decl_region_count, &[], &[]);
    }
    if seen_fns.insert((callee, inst_args.clone())) {
        *total_instances += 1;
        if *total_instances > limits.instances {
            return Err(vec![Diagnostic::limit(
                Phase::Types,
                "too many function instances",
                Some(span),
            )]);
        }
        queue.push_back((callee, inst_args));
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

#[allow(clippy::too_many_arguments)]
fn walk_budget_expr(
    items: &Items<'_>,
    types: &mut Types,
    thir: &ThirFn,
    owner: FnRef,
    subst_args: &[Ty],
    expr: &Expr,
    limits: Limits,
    seen_fns: &mut HashSet<(FnRef, Vec<Ty>)>,
    seen_closure_fns: &mut HashSet<(FnRef, Vec<Ty>, u32)>,
    visited_closures: &mut HashSet<u32>,
    queue: &mut VecDeque<(FnRef, Vec<Ty>)>,
    total_instances: &mut usize,
    cancel: Option<&CancellationToken>,
) -> Result<(), Vec<Diagnostic>> {
    check_cancel(cancel)?;
    match &expr.kind {
        ExprKind::Call {
            callee,
            type_args,
            args,
            ..
        } => {
            for a in args {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    a,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            record_budget_fn(
                items,
                types,
                *callee,
                type_args,
                subst_args,
                limits,
                expr.span,
                seen_fns,
                queue,
                total_instances,
            )?;
        }
        ExprKind::FnRef { func, type_args } => {
            record_budget_fn(
                items,
                types,
                *func,
                type_args,
                subst_args,
                limits,
                expr.span,
                seen_fns,
                queue,
                total_instances,
            )?;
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
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    a,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            let closed_self = {
                let s = if subst_args.is_empty() {
                    *self_ty
                } else {
                    types.subst(*self_ty, subst_args)
                };
                items.normalize_ty(s, types)
            };
            if !ty_is_open_or_err(types, closed_self, 0) {
                let closed_targs: Vec<Ty> = trait_args
                    .iter()
                    .map(|&t| {
                        let s = if subst_args.is_empty() {
                            t
                        } else {
                            types.subst(t, subst_args)
                        };
                        items.normalize_ty(s, types)
                    })
                    .collect();
                let closed_margs: Vec<Ty> = method_args
                    .iter()
                    .map(|&t| {
                        let s = if subst_args.is_empty() {
                            t
                        } else {
                            types.subst(t, subst_args)
                        };
                        items.normalize_ty(s, types)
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
                        record_budget_fn(
                            items,
                            types,
                            *fn_ref,
                            &impl_args,
                            &[],
                            limits,
                            expr.span,
                            seen_fns,
                            queue,
                            total_instances,
                        )?;
                        break;
                    }
                }
            }
        }
        ExprKind::Closure { id, captures } => {
            for c in captures {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    c,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            if visited_closures.insert(id.0)
                && let Some(cl) = thir.closures.get(id.0 as usize)
            {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &cl.body,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::ClosureFnRef(id) => {
            if seen_closure_fns.insert((owner, subst_args.to_vec(), id.0)) {
                *total_instances += 1;
                if *total_instances > limits.instances {
                    return Err(vec![Diagnostic::limit(
                        Phase::Types,
                        "too many function instances",
                        Some(expr.span),
                    )]);
                }
            }
            if visited_closures.insert(id.0)
                && let Some(cl) = thir.closures.get(id.0 as usize)
            {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &cl.body,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::Go {
            closure, captures, ..
        } => {
            for c in captures {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    c,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            if visited_closures.insert(closure.0)
                && let Some(cl) = thir.closures.get(closure.0 as usize)
            {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &cl.body,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::TaskReserveStart {
            reservation,
            closure,
            captures,
            ..
        } => {
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                reservation,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            for c in captures {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    c,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            if visited_closures.insert(closure.0)
                && let Some(cl) = thir.closures.get(closure.0 as usize)
            {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &cl.body,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::Select { arms } => {
            for arm in arms {
                for c in &arm.captures {
                    walk_budget_expr(
                        items,
                        types,
                        thir,
                        owner,
                        subst_args,
                        c,
                        limits,
                        seen_fns,
                        seen_closure_fns,
                        visited_closures,
                        queue,
                        total_instances,
                        cancel,
                    )?;
                }
                if visited_closures.insert(arm.closure.0)
                    && let Some(cl) = thir.closures.get(arm.closure.0 as usize)
                {
                    walk_budget_expr(
                        items,
                        types,
                        thir,
                        owner,
                        subst_args,
                        &cl.body,
                        limits,
                        seen_fns,
                        seen_closure_fns,
                        visited_closures,
                        queue,
                        total_instances,
                        cancel,
                    )?;
                }
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &arm.handler,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::Block(stmts) => {
            for s in stmts {
                match s {
                    Stmt::Let { init: e, .. } | Stmt::Expr(e) | Stmt::Defer(e) => {
                        walk_budget_expr(
                            items,
                            types,
                            thir,
                            owner,
                            subst_args,
                            e,
                            limits,
                            seen_fns,
                            seen_closure_fns,
                            visited_closures,
                            queue,
                            total_instances,
                            cancel,
                        )?;
                    }
                }
            }
        }
        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                cond,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                then,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            if let Some(o) = otherwise {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    o,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                scrutinee,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            for arm in arms {
                if let Some(g) = &arm.guard {
                    walk_budget_expr(
                        items,
                        types,
                        thir,
                        owner,
                        subst_args,
                        g,
                        limits,
                        seen_fns,
                        seen_closure_fns,
                        visited_closures,
                        queue,
                        total_instances,
                        cancel,
                    )?;
                }
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    &arm.body,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::While { cond, body } => {
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                cond,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                body,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
        }
        ExprKind::Field { base: e, .. }
        | ExprKind::TupleField { base: e, .. }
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
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                e,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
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
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                a,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                b,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
        }
        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                place,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            if let Some(s) = start {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    s,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
            if let Some(e) = end {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    e,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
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
            walk_budget_expr(
                items,
                types,
                thir,
                owner,
                subst_args,
                head,
                limits,
                seen_fns,
                seen_closure_fns,
                visited_closures,
                queue,
                total_instances,
                cancel,
            )?;
            for a in args {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    a,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::ForeignCall { args, .. }
        | ExprKind::Intrinsic { args, .. }
        | ExprKind::Adt { fields: args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::Array(args) => {
            for a in args {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    a,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::TaskTryReserve { group, .. } => {
            if let Some(g) = group {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    g,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
            }
        }
        ExprKind::Break(_, opt) | ExprKind::Return(opt) => {
            if let Some(e) = opt {
                walk_budget_expr(
                    items,
                    types,
                    thir,
                    owner,
                    subst_args,
                    e,
                    limits,
                    seen_fns,
                    seen_closure_fns,
                    visited_closures,
                    queue,
                    total_instances,
                    cancel,
                )?;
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
    Ok(())
}

fn compute_program_sigs_fp(
    modules: &[SemanticModuleInput<'_>],
    items: &Items<'_>,
    is_ct_flags: &[bool],
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-SEM-SIGS-V1\0");
    h.update(&(modules.len() as u64).to_le_bytes());
    for m in modules {
        h.update(m.path.as_bytes());
        h.update(b"\0");
        h.update(&(m.ast.items.len() as u64).to_le_bytes());
        for item in &m.ast.items {
            hash_item_signature(&mut h, item);
        }
    }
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

fn hash_item_signature(h: &mut FingerprintBuilder, item: &ast::Item) {
    h.update(&[u8::from(item.public)]);
    match &item.kind {
        ast::ItemKind::Function(f) => {
            h.update(b"F\0");
            hash_fn_signature(h, f);
        }
        ast::ItemKind::Aggregate(agg) => {
            h.update(b"A\0");
            h.update(agg.name.as_bytes());
            h.update(b"\0");
            for g in &agg.generics {
                h.update(g.name.as_bytes());
                h.update(b"\0");
            }
            for field in &agg.fields {
                h.update(field.name.as_bytes());
                h.update(b":");
                h.update(zil_syntax::print::print_type(&field.ty).as_bytes());
                h.update(b"\0");
            }
            h.update(&(agg.methods.len() as u64).to_le_bytes());
            for m in &agg.methods {
                hash_item_signature(h, m);
            }
        }
        ast::ItemKind::Impl(imp) => {
            h.update(b"I\0");
            for g in &imp.generics {
                h.update(g.name.as_bytes());
                h.update(b"\0");
            }
            if let Some(tr) = &imp.trait_type {
                h.update(zil_syntax::print::print_type(tr).as_bytes());
            }
            h.update(b"\0");
            h.update(zil_syntax::print::print_type(&imp.target).as_bytes());
            h.update(b"\0");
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

fn hash_fn_signature(h: &mut FingerprintBuilder, f: &ast::Function) {
    h.update(f.name.as_bytes());
    h.update(b"\0");
    for g in &f.generics {
        h.update(g.name.as_bytes());
        h.update(b"\0");
    }
    for p in &f.params {
        h.update(&[u8::from(p.mutable)]);
        h.update(p.name.as_bytes());
        h.update(b":");
        h.update(zil_syntax::print::print_type(&p.ty).as_bytes());
        h.update(b"\0");
    }
    if let Some(rt) = &f.return_type {
        h.update(zil_syntax::print::print_type(rt).as_bytes());
    }
    h.update(b"\0");
    for wc in &f.where_clause {
        match &wc.subject {
            ast::BoundSubject::Type(t) => {
                h.update(zil_syntax::print::print_type(t).as_bytes());
            }
            ast::BoundSubject::Scope(s) => {
                h.update(s.as_bytes());
            }
        }
        for b in &wc.bounds {
            h.update(zil_syntax::print::print_type(b).as_bytes());
            h.update(b"+");
        }
        h.update(b"\0");
    }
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

fn compute_fn_ast_fps(modules: &[SemanticModuleInput<'_>], items: &Items<'_>) -> Vec<Fingerprint> {
    let mut attrs_by_span: HashMap<Span, (bool, &[ast::Attribute])> =
        HashMap::with_capacity(items.fns.len());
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
    items
        .fns
        .iter()
        .map(|fdecl| {
            let (public, attrs) = attrs_by_span
                .get(&fdecl.ast.span)
                .copied()
                .unwrap_or((false, &[]));
            observed::compute_fn_runtime_ast_fp(public, attrs, fdecl.ast)
        })
        .collect()
}

fn compute_fn_text_fps(modules: &[SemanticModuleInput<'_>], items: &Items<'_>) -> Vec<Fingerprint> {
    let texts: HashMap<FileId, &str> = modules.iter().map(|m| (m.file_id, m.text)).collect();
    items
        .fns
        .iter()
        .map(|fdecl| {
            let sp = fdecl.ast.span;
            let mut h = FingerprintBuilder::new();
            h.update(b"ZIL-FN-TEXT-V1\0");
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
    types: &'a Types,
    thir_fns: &'a [Option<Rc<ThirFn>>],
    fn_keys: Vec<Option<String>>,
    fn_ast_fps: Vec<Fingerprint>,
    fn_text_fps: Vec<Fingerprint>,
    fn_had_error: Vec<bool>,
    reused_frags: Vec<Option<Arc<FnSemanticFragment>>>,
    active_frag: Option<FnSemanticFragment>,
    top_id_counts: HashMap<(String, SymbolKind, String), u64>,
    fn_parent_gmap: HashMap<Span, HashMap<String, SymbolId>>,
    index: SemanticIndex,
    /// Lookup tables from internal typeck IDs to canonical SymbolIds.
    mod_symbols: Vec<SymbolId>,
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
        types: &'a Types,
        thir_fns: &'a [Option<Rc<ThirFn>>],
        program_sigs_fp: Fingerprint,
        fn_keys: Vec<Option<String>>,
        fn_ast_fps: Vec<Fingerprint>,
        fn_text_fps: Vec<Fingerprint>,
        fn_had_error: Vec<bool>,
        reused_frags: Vec<Option<Arc<FnSemanticFragment>>>,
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
            fn_keys,
            fn_ast_fps,
            fn_text_fps,
            fn_had_error,
            reused_frags,
            active_frag: None,
            top_id_counts: HashMap::new(),
            fn_parent_gmap: HashMap::new(),
            index: SemanticIndex {
                program_sigs_fp,
                ..SemanticIndex::default()
            },
            mod_symbols: Vec::new(),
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
                self.fn_had_error[i],
            );
            self.active_frag = Some(frag);

            let mut gmap = self
                .fn_parent_gmap
                .get(&fdecl.ast.span)
                .cloned()
                .unwrap_or_default();
            let extra =
                self.register_generic_params(fdecl.module, &fdecl.name, &fdecl.ast.generics, true);
            gmap.extend(extra);
            self.index_fn_ast_types(fdecl.module, fdecl.ast, &gmap);

            if let Some(thir) = self.thir_fns.get(i).and_then(|o| o.as_deref()) {
                let fref = FnRef(i as u32);
                self.index_thir_function(fref, fdecl, thir);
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
                    });
                    if let Some(alias_span) = alias_span
                        && alias_span != origin
                    {
                        self.add_ref(ReferenceEntry {
                            origin_span: alias_span,
                            target: target_sym,
                            ty: format!("module {display}"),
                            signature: Some(format!("module {display}")),
                            instantiation: None,
                            is_error: false,
                        });
                    }
                }
            }
            ast::ItemKind::Function(_) => {
                // Indexed per-function inside `collect_fn_fragments`.
            }
            ast::ItemKind::Aggregate(agg) => {
                let gmap = self.register_generic_params(midx, &agg.name, &agg.generics, false);
                for field in &agg.fields {
                    self.index_type_ref(midx, &field.ty, &gmap);
                }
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
            }
            ast::ItemKind::Trait(tr) => {
                let gmap = self.register_generic_params(midx, &tr.name, &tr.generics, false);
                for b in &tr.bounds {
                    self.index_type_ref(midx, b, &gmap);
                }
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
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                let owner = format!("impl#{impl_ord}");
                *impl_ord += 1;
                let gmap = self.register_generic_params(midx, &owner, &imp.generics, false);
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
                for b in &ta.bounds {
                    self.index_type_ref(midx, b, &gmap);
                }
                if let Some(v) = &ta.value {
                    self.index_type_ref(midx, v, &gmap);
                }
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

    fn index_fn_ast_types(
        &mut self,
        midx: ModIdx,
        f: &ast::Function,
        gmap: &HashMap<String, SymbolId>,
    ) {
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
                                    self.add_ref(ReferenceEntry {
                                        origin_span: fspan,
                                        target: sym_id,
                                        ty: fty,
                                        signature: None,
                                        instantiation: None,
                                        is_error: false,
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
                        });
                        return;
                    }
                } else if path.len() >= 2 {
                    // Record module qualifier reference (`model` in `model.Point`).
                    if let Some(target_mod) = self
                        .items
                        .modules
                        .get(midx.0 as usize)
                        .and_then(|ms| ms.imports.get(&path[0]).copied())
                        && let Some(msym) = self.mod_symbols.get(target_mod.0 as usize).cloned()
                    {
                        let mspan = seg_spans.first().copied().unwrap_or(ty_ref.span);
                        let mname = self.mod_path(target_mod);
                        self.add_ref(ReferenceEntry {
                            origin_span: mspan,
                            target: msym,
                            ty: format!("module {mname}"),
                            signature: Some(format!("module {mname}")),
                            instantiation: None,
                            is_error: false,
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
                if let Some(item_ref) = self.items.lookup_item(midx, path)
                    && let Some(target_sym) = self.symbol_for_item_ref(item_ref)
                {
                    let last = path.last().map(String::as_str).unwrap_or("");
                    let span = self
                        .name_spans(ty_ref.span.file)
                        .and_then(|ns| ns.type_path_spans.get(&ty_ref.span))
                        .and_then(|segs| segs.last().copied())
                        .unwrap_or(ty_ref.span);
                    self.add_ref(ReferenceEntry {
                        origin_span: span,
                        target: target_sym,
                        ty: format!("dyn {last}"),
                        signature: None,
                        instantiation: None,
                        is_error: false,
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
                        self.add_ref(ReferenceEntry {
                            origin_span: self.decl_span(pat.span),
                            target: sym_id.clone(),
                            ty: ty_str,
                            signature: None,
                            instantiation: None,
                            is_error: ty_contains_error(self.types, pat.ty),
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
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym_id.clone(),
                        ty: ty_str,
                        signature: None,
                        instantiation: None,
                        is_error: is_err,
                    });
                }
            }
            ExprKind::Capture(idx) => {
                if let Some(Some(sym_id)) = capture_symbols.get(*idx as usize) {
                    let display_ty = self
                        .lookup_symbol(sym_id)
                        .map(|s| s.ty.clone())
                        .unwrap_or(ty_str);
                    self.add_ref(ReferenceEntry {
                        origin_span: expr.span,
                        target: sym_id.clone(),
                        ty: display_ty,
                        signature: None,
                        instantiation: None,
                        is_error: is_err,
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
                                });
                            }
                            if qsegs.len() >= 2
                                && let Some((mspan, mname_tok)) = qsegs.first().copied()
                                && let Some(target_mod) = self
                                    .items
                                    .modules
                                    .get(fdecl.module.0 as usize)
                                    .and_then(|ms| ms.imports.get(mname_tok).copied())
                                && let Some(msym) =
                                    self.mod_symbols.get(target_mod.0 as usize).cloned()
                            {
                                let mname = self.mod_path(target_mod);
                                self.add_ref(ReferenceEntry {
                                    origin_span: mspan,
                                    target: msym,
                                    ty: format!("module {mname}"),
                                    signature: Some(format!("module {mname}")),
                                    instantiation: None,
                                    is_error: false,
                                });
                            }
                        } else if let Some((mspan, mname_tok)) = qsegs.first().copied()
                            && let Some(target_mod) = self
                                .items
                                .modules
                                .get(fdecl.module.0 as usize)
                                .and_then(|ms| ms.imports.get(mname_tok).copied())
                            && let Some(msym) = self.mod_symbols.get(target_mod.0 as usize).cloned()
                        {
                            let mname = self.mod_path(target_mod);
                            self.add_ref(ReferenceEntry {
                                origin_span: mspan,
                                target: msym,
                                ty: format!("module {mname}"),
                                signature: Some(format!("module {mname}")),
                                instantiation: None,
                                is_error: false,
                            });
                        }
                    }
                    self.add_ref(ReferenceEntry {
                        origin_span: origin,
                        target: sym_id,
                        ty: ty_str,
                        signature: None,
                        instantiation: inst,
                        is_error: is_err,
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
                    self.index_thir_expr(fref, fdecl, thir, &cl_locals, &cap_syms, &cl.body);
                }
            }
            ExprKind::Block(stmts) => {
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
                for arm in arms {
                    self.index_thir_pat(fdecl, local_symbols, &arm.pattern);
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
            }
            | ExprKind::DynCall {
                object: head, args, ..
            } => {
                self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, head);
                for a in args {
                    self.index_thir_expr(fref, fdecl, thir, local_symbols, capture_symbols, a);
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
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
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
        if let Some(target_mod) = self
            .items
            .modules
            .get(caller_mod.0 as usize)
            .and_then(|ms| ms.imports.get(first_ident).copied())
            && let Some(msym) = self.mod_symbols.get(target_mod.0 as usize).cloned()
        {
            let mname = self.mod_path(target_mod);
            self.add_ref(ReferenceEntry {
                origin_span: first_span,
                target: msym,
                ty: format!("module {mname}"),
                signature: Some(format!("module {mname}")),
                instantiation: None,
                is_error: false,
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
            });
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

fn format_ty(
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
        TyData::Var(_) => "<unknown>".to_owned(),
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

fn span_contains_inclusive(sp: Span, offset: usize) -> bool {
    sp.start <= offset && offset <= sp.end
}
