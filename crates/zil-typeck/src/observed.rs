//! Function-level observed-dependency tracking, two-phase dirty-producer early
//! cutoff, and fail-closed span remapping for incremental compilation.
//!
//! ## Soundness & Trust Boundary
//! - Observed-dependency records NEVER serve as safety or proof authority: fresh
//!   `verify_ct_original_definitions`, `check_fidelity_with_modules`, and
//!   `check_module` (`verification_runs == 1`) ALWAYS execute on the assembled IR.
//! - Any unmodeled feature (compile-time `#(...)` / `#if` / `#for` / `#emit`,
//!   closures, `dyn` trait objects, generic/inline callees, opaque returns,
//!   ambiguous or unmapped spans, or duplicate top-level names) fails closed to
//!   fresh inference and lowering.

use crate::ModuleInput;
use crate::domain_borrow_deps::BodyDomainSummary;
use crate::effective_sig::{EffectiveDomainBorrowDep, EffectiveSuspendCondition};
use crate::incremental::{attrs_has_inline, body_contains_suspend, module_has_comptime};
use crate::items::{FnDecl, FnRoleSpec, Items, TraitBound};
use crate::suspend_summary::ModuleSuspendSummary;
use crate::ty::{AdtRef, OpaqueKind, Ty, TyData, Types};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use zil_base::{Fingerprint, FingerprintBuilder, NodeId, Span};
use zil_ir::body::{
    AdtId, AdtKind, AggregateKind, Body, Callee, DynId, FnId, FnRole, FnSig, InstructionKind,
    IntrinsicOp, Local, Module, Mutability, Operand, OperandRole, Place, PlaceAccess, PlaceRoot,
    Projection, Rvalue, Terminator, TyId, TyKind, TyTable,
};
use zil_syntax::ast;

/// Optional inputs enabling function-level observed-dependency tracking and
/// two-phase early-cutoff reuse in [`crate::lower_program_with_observed`].
pub struct ObservedContext<'b> {
    pub file_ids: &'b [u32],
    pub text_fps: &'b [Fingerprint],
    pub coherence_fps: &'b [Fingerprint],
    pub prev: Option<&'b ObservedBaseline>,
    pub suspend_summaries: Option<&'b crate::ProgramSuspendSummaries>,
}

/// Fail-closed 1-to-1 span and `NodeId` bijection between a baseline function
/// AST and a structurally identical function AST in an edited file (e.g., after
/// comment, erased formal item, or unrelated sibling edits shift byte offsets).
#[derive(Clone, Debug)]
pub(crate) struct FnSpanRemap {
    prev_decl_span: Span,
    curr_decl_span: Span,
    span_map: HashMap<Span, Span>,
    /// Maps `prev_span.start as u32` -> `Some(curr_span.start as u32)` when unique,
    /// or `None` when two distinct source spans share a start offset and map to
    /// different target offsets (fail-closed ambiguity sentinel).
    start_map: HashMap<u32, Option<u32>>,
}

impl FnSpanRemap {
    pub(crate) fn build(prev_spans: &[Span], curr_spans: &[Span]) -> Option<Self> {
        if prev_spans.is_empty() || prev_spans.len() != curr_spans.len() {
            return None;
        }
        let prev_decl_span = prev_spans[0];
        let curr_decl_span = curr_spans[0];
        let mut span_map: HashMap<Span, Span> = HashMap::with_capacity(prev_spans.len());
        let mut start_map: HashMap<u32, Option<u32>> = HashMap::with_capacity(prev_spans.len());
        for (&ps, &cs) in prev_spans.iter().zip(curr_spans.iter()) {
            if let Some(&existing) = span_map.get(&ps) {
                if existing != cs {
                    return None;
                }
            } else {
                span_map.insert(ps, cs);
            }
            if ps.file == prev_decl_span.file {
                let pstart = u32::try_from(ps.start).ok()?;
                let cstart = u32::try_from(cs.start).ok()?;
                match start_map.get_mut(&pstart) {
                    None => {
                        start_map.insert(pstart, Some(cstart));
                    }
                    Some(slot) => {
                        if *slot != Some(cstart) {
                            *slot = None;
                        }
                    }
                }
            }
        }
        Some(Self {
            prev_decl_span,
            curr_decl_span,
            span_map,
            start_map,
        })
    }

    #[inline]
    pub(crate) fn prev_decl_node(&self) -> NodeId {
        NodeId(u32::try_from(self.prev_decl_span.start).unwrap_or(u32::MAX))
    }

    #[inline]
    pub(crate) fn curr_decl_node(&self) -> NodeId {
        NodeId(u32::try_from(self.curr_decl_span.start).unwrap_or(u32::MAX))
    }

    #[inline]
    pub(crate) fn remap_span(&self, sp: Span) -> Option<Span> {
        if let Some(&mapped) = self.span_map.get(&sp) {
            return Some(mapped);
        }
        // Pass through synthetic zero-length `Span::default()` emitted for empty blocks
        // (e.g. `Builder::new`) uniformly across all files including `FileId(0)`.
        if sp == Span::default() && self.prev_decl_span != Span::default() {
            return Some(sp);
        }
        None
    }

    #[inline]
    pub(crate) fn remap_node_start(&self, node: NodeId) -> Option<NodeId> {
        self.start_map
            .get(&node.0)
            .and_then(|slot| *slot)
            .map(NodeId)
    }
}

/// Observed read set of a single function extracted from its stripped runtime AST.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FnObservedDeps {
    /// Qualified `(target_module_path, bare_symbol)` accesses (`alias.sym`),
    /// covering both positive lookups and negative lookups (absent symbols).
    pub qualified_reads: BTreeSet<(String, String)>,
    /// Canonical paths of imported modules referenced by this function.
    pub imported_mods_touched: BTreeSet<String>,
    /// Unqualified identifiers referenced by this function (captures same-module
    /// function calls AND detects shadowing when a new local item matches).
    pub unqualified_idents: BTreeSet<String>,
    /// Member / method names referenced via `x.m`, `.m`, or `x?.m` (tracks concrete
    /// inherent `impl` method dependencies for early cutoff).
    pub method_calls: BTreeSet<String>,
    /// Fail-closed flag when the function uses compile-time forms, closures,
    /// `dyn` trait objects, or unresolved constructs.
    pub uses_unmodeled_feature: bool,
}

/// Pure Body-IR interprocedural effect summary capturing parameter-to-return
/// borrow provenance (whole-value and per-field), structural mutation, address
/// stores, receiver field accesses, suspension, and serial executor entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyEffectSummary {
    /// Parameter indices (`0..64`) whose value/borrow may flow into the return value.
    pub return_param_mask: u64,
    /// Per-field parameter masks when the return value is an aggregate/tuple (`None` = top/unknown).
    pub ret_field_param_masks: Option<Vec<u64>>,
    /// Parameter indices (`0..64`) whose target may be structurally mutated.
    pub mutating_params: u64,
    /// Parameter indices (`0..64`) through which an address-bearing value may be stored.
    pub addr_store_params: u64,
    /// Receiver field accesses `(field_idx, write)` on param 0 (`None` = whole/unknown).
    pub receiver_fields: Option<Vec<(u32, bool)>>,
    pub may_suspend_ir: bool,
    pub enters_serial_ir: bool,
    /// Fail-closed marker when the body exceeds 64 params or uses indirect/closure/dyn/user-drop calls.
    pub has_unmodeled_effect: bool,
}

/// Canonical resolved producer function dependency emitted by `zil-typeck` for
/// direct publication into `zil_db::ObservedGraph`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResolvedFnDep {
    /// Canonical `items.fns` name of the producer (e.g. `"Item::take_x"`, `"leaf.f"`).
    pub producer_name: String,
    /// Logical module path of the producer function.
    pub producer_module: String,
    /// True when the consumer observes the producer's `Implementation` dimension
    /// (generic, `#[inline]`, or compile-time expanded callee).
    pub observes_implementation: bool,
    /// True when the edge comes from a conservative candidate set rather than
    /// a uniquely resolved IR call site.
    pub conservative: bool,
}

/// Per-function observed record persisted in [`ObservedBaseline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnObservedRecord {
    pub module_path: String,
    pub bare_name: String,
    pub public: bool,
    pub is_top_level: bool,
    pub is_generic_or_ct_or_inline: bool,
    pub runtime_ast_fp: Fingerprint,
    pub spans: Arc<[Span]>,
    pub sig_fp: Fingerprint,
    pub effect_fp: Fingerprint,
    pub may_suspend: bool,
    pub deps: Arc<FnObservedDeps>,
    /// Resolved producer function edges produced directly by typeck/lowering so
    /// graph publication never re-derives method/function resolution heuristics.
    pub resolved_fn_deps: Vec<ResolvedFnDep>,
    /// True when `resolved_fn_deps` covers all function/method calls exactly;
    /// `false` when conservative candidate sets or indirect/dyn/closure/generic
    /// dispatch was present.
    pub edges_complete: bool,
    pub(crate) domain_summary: Option<Arc<BodyDomainSummary>>,
    pub body_effects: Arc<BodyEffectSummary>,
}

/// Per-top-level-function lightweight syntax record inside [`ModuleObservedRecord`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopFnSyntaxRecord {
    pub public: bool,
    pub is_generic_or_ct_or_inline: bool,
    pub runtime_ast_fp: Fingerprint,
    pub deps: Arc<FnObservedDeps>,
    pub spans: Arc<[Span]>,
}

/// Per-module structural record persisted in [`ObservedBaseline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleObservedRecord {
    pub logical_path: String,
    pub file_id: u32,
    pub text_fp: Fingerprint,
    pub has_comptime: bool,
    pub has_duplicate_fn_names: bool,
    pub imports_fp: Fingerprint,
    pub import_targets: BTreeMap<String, String>,
    /// Canonical hash of all non-top-level-function, non-erased items
    /// (structs, enums, traits, `impl` blocks, type aliases, consts, externs, non-erased meta).
    pub non_fn_items_fp: Fingerprint,
    /// Fine-grained `CoherenceIndex` fingerprint covering reachable `impl` buckets.
    pub coherence_fp: Fingerprint,
    pub pub_fn_names: BTreeSet<String>,
    pub local_fn_names: BTreeSet<String>,
    pub top_fns: BTreeMap<String, TopFnSyntaxRecord>,
}

/// Verified function-level observed-dependency baseline captured after lowering
/// and retained in session snapshots once `zil-check::verify` succeeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservedBaseline {
    pub modules: BTreeMap<String, Arc<ModuleObservedRecord>>,
    pub module_transitive_non_fn_fps: BTreeMap<String, Fingerprint>,
    pub module_transitive_text_fps: BTreeMap<String, Fingerprint>,
    pub fns: BTreeMap<Arc<str>, Arc<FnObservedRecord>>,
}

/// Current-compilation structural snapshot built before function inference.
pub(crate) struct CurrentObservedProgram<'a> {
    pub(crate) modules: BTreeMap<String, Arc<ModuleObservedRecord>>,
    pub(crate) mod_by_idx: Vec<Arc<ModuleObservedRecord>>,
    pub(crate) module_transitive_non_fn_fps: BTreeMap<String, Fingerprint>,
    pub(crate) module_transitive_text_fps: BTreeMap<String, Fingerprint>,
    /// Per `items.fns[i]` metadata.
    pub(crate) fn_meta: Vec<CurrentFnMeta<'a>>,
}

#[derive(Clone, Debug)]
pub(crate) struct CurrentFnMeta<'a> {
    pub(crate) module_path: &'a str,
    pub(crate) bare_name: &'a str,
    pub(crate) public: bool,
    pub(crate) is_top_level: bool,
    pub(crate) is_generic_or_ct_or_inline: bool,
    pub(crate) runtime_ast_fp: Fingerprint,
    pub(crate) deps: Arc<FnObservedDeps>,
    pub(crate) spans: Arc<[Span]>,
}

/// Initial classification of every `items.fns[i]` root function before Phase B.
#[derive(Clone, Debug)]
pub(crate) enum FnReuseStatus {
    /// Function and all its transitive inputs are unchanged; reuse immediately.
    ReuseImmediate(Option<FnSpanRemap>),
    /// Function body & non-fn context are unchanged; only depends on `(sig_fp, effect_fp)`
    /// of dirty/tentative non-generic, non-inline, non-CT functions.
    TentativeReuse(Option<FnSpanRemap>),
    /// Must be freshly inferred and lowered.
    Dirty,
}

/// Planned reuse, dirty generic templates, and active SCC condensation DAG levels.
pub(crate) struct ObservedPlan {
    pub(crate) status: Vec<FnReuseStatus>,
    /// True only when `items.fns[i]` took the exact unchanged transitive text + coherence
    /// closure fast path (independent of whether `span_remap` is `None`).
    pub(crate) clean_closure: Vec<bool>,
    /// Member `items.fns` indices for each active SCC ID `cid`.
    pub(crate) scc_members: Vec<Vec<usize>>,
    /// Reverse edges: `scc_consumers[prod_cid]` lists consumer SCC IDs observing `prod_cid`.
    pub(crate) scc_consumers: Vec<Vec<usize>>,
    /// True when `cid` contains at least one initially `Dirty` function.
    pub(crate) scc_initially_dirty: Vec<bool>,
    /// Strictly bottom-up topological levels of active SCC IDs (`prod_level < cons_level`).
    pub(crate) scc_levels: Vec<Vec<usize>>,
    /// Non-CT generic functions in changed/affected module closures (or calling modified
    /// `impl` methods) that must be eagerly typechecked even if uninstantiated.
    pub(crate) dirty_generic_fns: Vec<usize>,
}

fn hash_bytes(h: &mut FingerprintBuilder, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn hash_attrs_canonical(h: &mut FingerprintBuilder, attrs: &[ast::Attribute]) {
    h.update(&(attrs.len() as u64).to_le_bytes());
    for a in attrs {
        h.update(&(a.path.len() as u64).to_le_bytes());
        for seg in &a.path {
            hash_bytes(h, seg);
        }
        match &a.string_value {
            Some(sv) => {
                h.update(b"S1");
                hash_bytes(h, sv);
            }
            None => h.update(b"S0"),
        }
        h.update(&(a.arguments.len() as u64).to_le_bytes());
        for arg in &a.arguments {
            let printed = zil_syntax::print::print_expr(arg);
            hash_bytes(h, &printed);
        }
    }
}

fn fn_has_type_or_const_generics(f: &ast::Function) -> bool {
    f.generics
        .iter()
        .any(|g| !matches!(g.kind, ast::GenericParamKind::Scope))
}

fn type_ref_has_ct_or_anon_bound(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            (path.len() == 1 && path[0] == "Type")
                || args.iter().any(generic_arg_has_ct_or_anon_bound)
        }
        ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => true,
        ast::TypeKind::Ref { ty, .. }
        | ast::TypeKind::ScopePtr { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::ForScope { ty, .. }
        | ast::TypeKind::Group(ty) => type_ref_has_ct_or_anon_bound(ty),
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_has_ct_or_anon_bound(ok) || type_ref_has_ct_or_anon_bound(err)
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            ts.iter().any(type_ref_has_ct_or_anon_bound)
        }
        ast::TypeKind::Array { element, .. } => type_ref_has_ct_or_anon_bound(element),
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            params.iter().any(type_ref_has_ct_or_anon_bound)
                || type_ref_has_ct_or_anon_bound(result)
        }
        ast::TypeKind::Dyn { args, .. } => args.iter().any(generic_arg_has_ct_or_anon_bound),
        ast::TypeKind::Wildcard => false,
    }
}

fn generic_arg_has_ct_or_anon_bound(arg: &ast::GenericArg) -> bool {
    match arg {
        ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => false,
        ast::GenericArg::Type(t) => type_ref_has_ct_or_anon_bound(t),
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => type_ref_has_ct_or_anon_bound(value),
            ast::DynBindingKind::Constant { ty, .. } => type_ref_has_ct_or_anon_bound(ty),
            ast::DynBindingKind::Method { arguments, .. } => {
                arguments.iter().any(generic_arg_has_ct_or_anon_bound)
            }
        },
    }
}

fn fn_is_generic_or_ct_or_inline(f: &ast::Function, attrs: &[ast::Attribute]) -> bool {
    fn_has_type_or_const_generics(f)
        || attrs_has_inline(attrs)
        || f.params
            .iter()
            .any(|p| type_ref_has_ct_or_anon_bound(&p.ty))
        || f.return_type
            .as_ref()
            .is_some_and(type_ref_has_ct_or_anon_bound)
}

pub(crate) fn compute_fn_runtime_ast_fp(
    public: bool,
    attrs: &[ast::Attribute],
    f: &ast::Function,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-FN-AST-V1\0");
    h.update(&[u8::from(public)]);
    hash_attrs_canonical(&mut h, attrs);
    let printed = zil_syntax::print::print_function(f);
    hash_bytes(&mut h, &printed);
    h.digest()
}

/// Extracts observed reads from a stripped runtime `ast::Function`.
pub(crate) fn extract_fn_observed_deps(
    f: &ast::Function,
    import_targets: &BTreeMap<String, String>,
) -> FnObservedDeps {
    let mut out = FnObservedDeps::default();
    for g in &f.generics {
        match &g.kind {
            ast::GenericParamKind::Type(bs) => {
                for b in bs {
                    visit_ty_deps(b, import_targets, &mut out);
                }
            }
            ast::GenericParamKind::Scope => {}
            ast::GenericParamKind::Const(t) => visit_ty_deps(t, import_targets, &mut out),
        }
    }
    for p in &f.params {
        visit_ty_deps(&p.ty, import_targets, &mut out);
    }
    if let Some(rt) = &f.return_type {
        visit_ty_deps(rt, import_targets, &mut out);
    }
    for w in &f.where_clause {
        if let ast::BoundSubject::Type(t) = &w.subject {
            visit_ty_deps(t, import_targets, &mut out);
        }
        for b in &w.bounds {
            visit_ty_deps(b, import_targets, &mut out);
        }
    }
    if let Some(c) = &f.with_contract {
        visit_contract_deps(c, import_targets, &mut out);
    }
    match &f.body {
        ast::FunctionBody::Block(b) => visit_block_deps(b, import_targets, &mut out),
        ast::FunctionBody::Expression(e) => visit_expr_deps(e, import_targets, &mut out),
        ast::FunctionBody::Declaration => {}
    }
    out
}

fn visit_contract_deps(
    c: &ast::Contract,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    for item in &c.items {
        match item {
            ast::ContractItem::Sync(_) | ast::ContractItem::Trust(_) => {}
            ast::ContractItem::Access(acc) => {
                if let ast::AccessMode::Fields(fs) = &acc.mode {
                    for f in fs {
                        match f {
                            ast::FieldAccess::Place(_) => {}
                            ast::FieldAccess::Field { path, .. } => {
                                record_path_dep(path, import_targets, out);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn record_path_dep(
    path: &[String],
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    if path.is_empty() {
        return;
    }
    if path.len() >= 2
        && let Some(target_mod) = import_targets.get(&path[0])
    {
        out.imported_mods_touched.insert(target_mod.clone());
        out.qualified_reads
            .insert((target_mod.clone(), path[1].clone()));
        // Also record alias in unqualified_idents so adding a same-module item
        // shadowing the import alias invalidates this function.
        out.unqualified_idents.insert(path[0].clone());
        return;
    }
    out.unqualified_idents.insert(path[0].clone());
}

fn visit_generic_arg_deps(
    a: &ast::GenericArg,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match a {
        ast::GenericArg::Scope(_) => {}
        ast::GenericArg::Type(t) => visit_ty_deps(t, import_targets, out),
        ast::GenericArg::Const(e) => visit_expr_deps(e, import_targets, out),
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => visit_ty_deps(value, import_targets, out),
            ast::DynBindingKind::Constant { ty, value, .. } => {
                visit_ty_deps(ty, import_targets, out);
                visit_expr_deps(value, import_targets, out);
            }
            ast::DynBindingKind::Method { arguments, .. } => {
                for ga in arguments {
                    visit_generic_arg_deps(ga, import_targets, out);
                }
            }
        },
    }
}

fn visit_ty_deps(
    t: &ast::TypeRef,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match &t.kind {
        ast::TypeKind::Named { path, args } => {
            record_path_dep(path, import_targets, out);
            for a in args {
                visit_generic_arg_deps(a, import_targets, out);
            }
        }
        ast::TypeKind::Dyn {
            path,
            args,
            bindings,
            ..
        } => {
            out.uses_unmodeled_feature = true;
            record_path_dep(path, import_targets, out);
            for a in args {
                visit_generic_arg_deps(a, import_targets, out);
            }
            for b in bindings {
                match &b.kind {
                    ast::DynBindingKind::Type { value, .. } => {
                        visit_ty_deps(value, import_targets, out);
                    }
                    ast::DynBindingKind::Constant { ty, value, .. } => {
                        visit_ty_deps(ty, import_targets, out);
                        visit_expr_deps(value, import_targets, out);
                    }
                    ast::DynBindingKind::Method { arguments, .. } => {
                        for ga in arguments {
                            visit_generic_arg_deps(ga, import_targets, out);
                        }
                    }
                }
            }
        }
        ast::TypeKind::Ref { ty, .. }
        | ast::TypeKind::ScopePtr { ty, .. }
        | ast::TypeKind::RawPtr { ty, .. }
        | ast::TypeKind::Optional { ty }
        | ast::TypeKind::Relaxed(ty)
        | ast::TypeKind::ForScope { ty, .. }
        | ast::TypeKind::Group(ty) => visit_ty_deps(ty, import_targets, out),
        ast::TypeKind::ErrorUnion { ok, err } => {
            visit_ty_deps(ok, import_targets, out);
            visit_ty_deps(err, import_targets, out);
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            for x in ts {
                visit_ty_deps(x, import_targets, out);
            }
        }
        ast::TypeKind::AnonymousBound(ts) => {
            out.uses_unmodeled_feature = true;
            for x in ts {
                visit_ty_deps(x, import_targets, out);
            }
        }
        ast::TypeKind::Function {
            params,
            result,
            contract,
        } => {
            for p in params {
                visit_ty_deps(p, import_targets, out);
            }
            visit_ty_deps(result, import_targets, out);
            if let Some(c) = contract {
                visit_contract_deps(c, import_targets, out);
            }
        }
        ast::TypeKind::Callable { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                visit_ty_deps(p, import_targets, out);
            }
            visit_ty_deps(result, import_targets, out);
        }
        ast::TypeKind::Array { element, length } => {
            visit_ty_deps(element, import_targets, out);
            if let Some(l) = length {
                visit_expr_deps(l, import_targets, out);
            }
        }
        ast::TypeKind::Wildcard => {}
        ast::TypeKind::MetaEval(e) | ast::TypeKind::MetaSplice(e) => {
            out.uses_unmodeled_feature = true;
            visit_expr_deps(e, import_targets, out);
        }
        ast::TypeKind::MetaBlock(b) => {
            out.uses_unmodeled_feature = true;
            visit_block_deps(b, import_targets, out);
        }
    }
}

fn visit_block_deps(
    b: &ast::Block,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    for s in &b.statements {
        visit_stmt_deps(s, import_targets, out);
    }
    if let Some(tail) = &b.tail {
        visit_expr_deps(tail, import_targets, out);
    }
}

fn visit_stmt_deps(
    s: &ast::Stmt,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match &s.kind {
        ast::StmtKind::Empty => {}
        ast::StmtKind::Binding {
            pattern, ty, value, ..
        } => {
            visit_pat_deps(pattern, import_targets, out);
            if let Some(t) = ty {
                visit_ty_deps(t, import_targets, out);
            }
            visit_expr_deps(value, import_targets, out);
        }
        ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => {
            visit_expr_deps(e, import_targets, out);
        }
        ast::StmtKind::Defer(b) => {
            out.uses_unmodeled_feature = true;
            visit_block_deps(b, import_targets, out);
        }
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::CoalesceAssign { target, value }
        | ast::StmtKind::XorAssign { target, value } => {
            visit_expr_deps(target, import_targets, out);
            visit_expr_deps(value, import_targets, out);
        }
        ast::StmtKind::Meta(m) => match m {
            ast::MetaStatement::Formal(_) => {}
            ast::MetaStatement::If { .. }
            | ast::MetaStatement::For { .. }
            | ast::MetaStatement::Emit(_) => {
                out.uses_unmodeled_feature = true;
            }
        },
    }
}

fn visit_cond_deps(
    c: &ast::Condition,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match c {
        ast::Condition::Expression(e) => visit_expr_deps(e, import_targets, out),
        ast::Condition::Let { pattern, value } => {
            visit_pat_deps(pattern, import_targets, out);
            visit_expr_deps(value, import_targets, out);
        }
    }
}

fn visit_pat_deps(
    p: &ast::Pattern,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match &p.kind {
        ast::PatternKind::Name(_) | ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
        ast::PatternKind::BindRef { pattern, .. }
        | ast::PatternKind::BindSome { pattern }
        | ast::PatternKind::Deref { pattern, .. }
        | ast::PatternKind::ErrorArm { pattern, .. } => {
            visit_pat_deps(pattern, import_targets, out);
        }
        ast::PatternKind::Tuple(ps) => {
            for x in ps {
                visit_pat_deps(x, import_targets, out);
            }
        }
        ast::PatternKind::Constructor {
            path, arguments, ..
        } => {
            record_path_dep(path, import_targets, out);
            for a in arguments {
                visit_pat_deps(a, import_targets, out);
            }
        }
        ast::PatternKind::RecordConstructor { path, fields, .. } => {
            record_path_dep(path, import_targets, out);
            for f in fields {
                visit_pat_deps(&f.pattern, import_targets, out);
            }
        }
    }
}

fn visit_expr_deps(
    e: &ast::Expr,
    import_targets: &BTreeMap<String, String>,
    out: &mut FnObservedDeps,
) {
    match &e.kind {
        ast::ExprKind::Literal(_) | ast::ExprKind::Continue(_) => {}
        ast::ExprKind::ReceiverMember(name) => {
            out.method_calls.insert(name.clone());
        }
        ast::ExprKind::Name(n) => {
            out.unqualified_idents.insert(n.clone());
        }
        ast::ExprKind::Member { object, member } => {
            match member {
                ast::MemberName::Name(sym) => {
                    out.method_calls.insert(sym.clone());
                }
                ast::MemberName::Constrained { name, .. } => {
                    out.method_calls.insert(name.clone());
                }
                ast::MemberName::TupleIndex(_) => {}
            }
            if let ast::ExprKind::Name(alias) = &object.kind
                && let Some(target_mod) = import_targets.get(alias)
            {
                out.imported_mods_touched.insert(target_mod.clone());
                out.unqualified_idents.insert(alias.clone());
                match member {
                    ast::MemberName::Name(sym) => {
                        out.qualified_reads
                            .insert((target_mod.clone(), sym.clone()));
                    }
                    ast::MemberName::Constrained { name, owner } => {
                        out.qualified_reads
                            .insert((target_mod.clone(), name.clone()));
                        visit_ty_deps(owner, import_targets, out);
                    }
                    ast::MemberName::TupleIndex(_) => {
                        out.uses_unmodeled_feature = true;
                    }
                }
                return;
            }
            visit_expr_deps(object, import_targets, out);
            if let ast::MemberName::Constrained { owner, .. } = member {
                visit_ty_deps(owner, import_targets, out);
            }
        }
        ast::ExprKind::Group(x)
        | ast::ExprKind::Not { expr: x }
        | ast::ExprKind::Neg { expr: x }
        | ast::ExprKind::Borrow { expr: x, .. }
        | ast::ExprKind::Deref { expr: x }
        | ast::ExprKind::NumericCast { expr: x, .. }
        | ast::ExprKind::Place { expr: x, .. }
        | ast::ExprKind::AddrOf { expr: x, .. }
        | ast::ExprKind::Propagate { expr: x } => visit_expr_deps(x, import_targets, out),
        ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
            if let Some(x) = opt {
                visit_expr_deps(x, import_targets, out);
            }
        }
        ast::ExprKind::Ascribed { ty, value } => {
            visit_ty_deps(ty, import_targets, out);
            visit_expr_deps(value, import_targets, out);
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                visit_expr_deps(x, import_targets, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            visit_expr_deps(value, import_targets, out);
            visit_expr_deps(length, import_targets, out);
        }
        ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => {
            visit_expr_deps(left, import_targets, out);
            visit_expr_deps(right, import_targets, out);
        }
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            visit_expr_deps(object, import_targets, out);
            if let Some(s) = start {
                visit_expr_deps(s, import_targets, out);
            }
            if let Some(e) = end {
                visit_expr_deps(e, import_targets, out);
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            visit_expr_deps(expr, import_targets, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Member { member, .. } => match member {
                        ast::MemberName::Name(sym) => {
                            out.method_calls.insert(sym.clone());
                        }
                        ast::MemberName::Constrained { name, owner } => {
                            out.method_calls.insert(name.clone());
                            visit_ty_deps(owner, import_targets, out);
                        }
                        ast::MemberName::TupleIndex(_) => {}
                    },
                    ast::ChainStep::Index { index, .. } => {
                        visit_expr_deps(index, import_targets, out);
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            visit_expr_deps(s, import_targets, out);
                        }
                        if let Some(e) = end {
                            visit_expr_deps(e, import_targets, out);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            visit_expr_deps(&a.value, import_targets, out);
                        }
                    }
                    ast::ChainStep::TypeApply { arguments, .. } => {
                        for a in arguments {
                            visit_generic_arg_deps(a, import_targets, out);
                        }
                    }
                    ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
        }
        ast::ExprKind::TypeApply { callee, arguments } => {
            visit_expr_deps(callee, import_targets, out);
            for a in arguments {
                visit_generic_arg_deps(a, import_targets, out);
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            visit_expr_deps(callee, import_targets, out);
            for a in arguments {
                visit_expr_deps(&a.value, import_targets, out);
            }
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                visit_expr_deps(t, import_targets, out);
            }
            if let Some(b) = base {
                visit_expr_deps(b, import_targets, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    visit_expr_deps(v, import_targets, out);
                } else {
                    // Shorthand `Record { f }` lowers as `ExprKind::Name(f)`.
                    out.unqualified_idents.insert(f.name.clone());
                }
            }
        }
        ast::ExprKind::Match { value, arms } => {
            visit_expr_deps(value, import_targets, out);
            for arm in arms {
                visit_pat_deps(&arm.pattern, import_targets, out);
                if let Some(g) = &arm.guard {
                    visit_expr_deps(g, import_targets, out);
                }
                visit_expr_deps(&arm.body, import_targets, out);
            }
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            visit_cond_deps(condition, import_targets, out);
            visit_block_deps(then_body, import_targets, out);
            if let Some(eb) = else_body {
                visit_expr_deps(eb, import_targets, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            visit_cond_deps(condition, import_targets, out);
            visit_block_deps(body, import_targets, out);
        }
        ast::ExprKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            // `for` loops implicitly desugar to `next` and optional `Close::close` method calls.
            out.method_calls.insert("next".to_owned());
            out.method_calls.insert("close".to_owned());
            visit_pat_deps(pattern, import_targets, out);
            visit_expr_deps(iterable, import_targets, out);
            visit_block_deps(body, import_targets, out);
        }
        ast::ExprKind::Loop { body, .. }
        | ast::ExprKind::Unsafe(body)
        | ast::ExprKind::Merge { body, .. }
        | ast::ExprKind::SyncBlock { block: body }
        | ast::ExprKind::SerialBlock { body, .. }
        | ast::ExprKind::Block { block: body, .. } => visit_block_deps(body, import_targets, out),
        ast::ExprKind::Go { body, .. } => {
            out.uses_unmodeled_feature = true;
            match body {
                ast::GoBody::Expr(inner) => visit_expr_deps(inner, import_targets, out),
                ast::GoBody::Block(block) => visit_block_deps(block, import_targets, out),
            }
        }
        ast::ExprKind::Select { arms } => {
            out.uses_unmodeled_feature = true;
            for arm in arms {
                visit_pat_deps(&arm.pattern, import_targets, out);
                visit_expr_deps(&arm.candidate, import_targets, out);
                visit_expr_deps(&arm.handler, import_targets, out);
            }
        }
        ast::ExprKind::Closure {
            params,
            return_type,
            body,
            ..
        } => {
            out.uses_unmodeled_feature = true;
            for p in params {
                if let Some(t) = &p.ty {
                    visit_ty_deps(t, import_targets, out);
                }
            }
            if let Some(r) = return_type {
                visit_ty_deps(r, import_targets, out);
            }
            visit_expr_deps(body, import_targets, out);
        }
        ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {
            out.uses_unmodeled_feature = true;
        }
    }
}

fn build_module_observed_record(
    m: &ModuleInput<'_>,
    file_id: u32,
    text_fp: Fingerprint,
    coherence_fp: Fingerprint,
    prev: Option<&Arc<ModuleObservedRecord>>,
) -> Arc<ModuleObservedRecord> {
    // Fast path: unmodified file reuses cached AST prints, span tables, and dep sets
    // in O(1) via `Arc::clone` when coherence also matches!
    if let Some(p) = prev
        && p.file_id == file_id
        && p.text_fp == text_fp
    {
        if p.coherence_fp == coherence_fp {
            return Arc::clone(p);
        }
        let mut cloned = (**p).clone();
        cloned.coherence_fp = coherence_fp;
        return Arc::new(cloned);
    }

    let has_comptime = module_has_comptime(m.ast);
    let mut import_targets = BTreeMap::new();
    let mut imp_h = FingerprintBuilder::new();
    imp_h.update(b"ZIL-MOD-IMPORTS-V1\0");
    let mut non_fn_h = FingerprintBuilder::new();
    non_fn_h.update(b"ZIL-MOD-NONFN-V1\0");

    let mut pub_fn_names = BTreeSet::new();
    let mut local_fn_names = BTreeSet::new();
    let mut has_duplicate_fn_names = false;
    let mut top_fn_items: Vec<(&ast::Item, &ast::Function)> = Vec::new();

    for item in &m.ast.items {
        match &item.kind {
            ast::ItemKind::Import(imp) => {
                let full = imp.path.join(".");
                let alias = imp
                    .alias
                    .as_deref()
                    .or_else(|| imp.path.last().map(String::as_str))
                    .unwrap_or("");
                imp_h.update(&[u8::from(imp.syntax)]);
                hash_bytes(&mut imp_h, &full);
                hash_bytes(&mut imp_h, alias);
                if !imp.syntax && !alias.is_empty() {
                    import_targets.insert(alias.to_string(), full);
                }
            }
            ast::ItemKind::Function(f) => {
                if !local_fn_names.insert(f.name.clone()) {
                    has_duplicate_fn_names = true;
                }
                if item.public {
                    pub_fn_names.insert(f.name.clone());
                }
                top_fn_items.push((item, f));
            }
            ast::ItemKind::Meta(
                ast::MetaItem::Spec { .. } | ast::MetaItem::Proof { .. } | ast::MetaItem::Formal(_),
            ) => {
                // Erased formal items never alter runtime lowering.
            }
            ast::ItemKind::Impl(imp) => {
                hash_attrs_canonical(&mut non_fn_h, &item.attributes);
                if imp.trait_type.is_none() && imp.generics.is_empty() {
                    let mut sig_only = item.clone();
                    if let ast::ItemKind::Impl(ref mut sig_imp) = sig_only.kind {
                        for m_item in &mut sig_imp.members {
                            hash_attrs_canonical(&mut non_fn_h, &m_item.attributes);
                            if let ast::ItemKind::Function(ref mut f) = m_item.kind
                                && !fn_is_generic_or_ct_or_inline(f, &m_item.attributes)
                                && f.name != "drop"
                                && f.name != "abandon"
                                && !matches!(f.body, ast::FunctionBody::Declaration)
                            {
                                f.body = ast::FunctionBody::Block(ast::Block {
                                    statements: Vec::new(),
                                    tail: None,
                                    span: Span::default(),
                                });
                            }
                        }
                    }
                    let printed = zil_syntax::print::print_item(&sig_only);
                    hash_bytes(&mut non_fn_h, &printed);
                } else {
                    let printed = zil_syntax::print::print_item(item);
                    hash_bytes(&mut non_fn_h, &printed);
                }
            }
            ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::TypeAlias(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Meta(
                ast::MetaItem::If { .. } | ast::MetaItem::For { .. } | ast::MetaItem::Emit(_),
            ) => {
                hash_attrs_canonical(&mut non_fn_h, &item.attributes);
                let printed = zil_syntax::print::print_item(item);
                hash_bytes(&mut non_fn_h, &printed);
            }
        }
    }

    let same_imports = prev.is_some_and(|p| p.import_targets == import_targets);
    let mut top_fns = BTreeMap::new();
    for (item, f) in top_fn_items {
        let is_gci = fn_is_generic_or_ct_or_inline(f, &item.attributes);
        let runtime_ast_fp = compute_fn_runtime_ast_fp(item.public, &item.attributes, f);
        let prev_tf = prev
            .and_then(|p| p.top_fns.get(&f.name))
            .filter(|ptf| ptf.runtime_ast_fp == runtime_ast_fp);
        let deps = if same_imports && let Some(ptf) = prev_tf {
            Arc::clone(&ptf.deps)
        } else {
            Arc::new(extract_fn_observed_deps(f, &import_targets))
        };
        let raw_spans = zil_syntax::print::collect_fn_spans(f);
        let spans: Arc<[Span]> = if let Some(ptf) = prev_tf
            && ptf.spans.as_ref() == raw_spans.as_slice()
        {
            Arc::clone(&ptf.spans)
        } else {
            Arc::from(raw_spans)
        };
        top_fns.insert(
            f.name.clone(),
            TopFnSyntaxRecord {
                public: item.public,
                is_generic_or_ct_or_inline: is_gci,
                runtime_ast_fp,
                deps,
                spans,
            },
        );
    }

    Arc::new(ModuleObservedRecord {
        logical_path: m.path.clone(),
        file_id,
        text_fp,
        has_comptime,
        has_duplicate_fn_names,
        imports_fp: imp_h.digest(),
        import_targets,
        non_fn_items_fp: non_fn_h.digest(),
        coherence_fp,
        pub_fn_names,
        local_fn_names,
        top_fns,
    })
}

fn compute_transitive_module_fps(
    modules: &BTreeMap<String, Arc<ModuleObservedRecord>>,
    prev: Option<&ObservedBaseline>,
) -> (BTreeMap<String, Fingerprint>, BTreeMap<String, Fingerprint>) {
    let mut non_fn_out = BTreeMap::new();
    let mut text_out = BTreeMap::new();
    for (path, root_rec) in modules {
        // Ultra-fast path for leaf modules (no imports) whose `ModuleObservedRecord`
        // was reused directly from `prev` via `Arc::ptr_eq`.
        if root_rec.import_targets.is_empty()
            && let Some(p) = prev
            && p.modules
                .get(path)
                .is_some_and(|pm| Arc::ptr_eq(root_rec, pm))
            && let (Some(&nf), Some(&tf)) = (
                p.module_transitive_non_fn_fps.get(path),
                p.module_transitive_text_fps.get(path),
            )
        {
            non_fn_out.insert(path.clone(), nf);
            text_out.insert(path.clone(), tf);
            continue;
        }

        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = vec![path.as_str()];
        let mut all_unchanged = prev.is_some();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(rec) = modules.get(cur) {
                if all_unchanged {
                    let prev_base = prev.expect("checked");
                    if !prev_base
                        .modules
                        .get(cur)
                        .is_some_and(|pm| Arc::ptr_eq(rec, pm))
                    {
                        all_unchanged = false;
                    }
                }
                for target in rec.import_targets.values() {
                    let in_curr = modules.contains_key(target);
                    if all_unchanged {
                        let prev_base = prev.expect("checked");
                        if prev_base.modules.contains_key(target) != in_curr {
                            all_unchanged = false;
                        }
                    }
                    if in_curr && !visited.contains(target.as_str()) {
                        stack.push(target.as_str());
                    }
                }
            }
        }
        if all_unchanged
            && let Some(p) = prev
            && let (Some(&nf), Some(&tf)) = (
                p.module_transitive_non_fn_fps.get(path),
                p.module_transitive_text_fps.get(path),
            )
        {
            non_fn_out.insert(path.clone(), nf);
            text_out.insert(path.clone(), tf);
            continue;
        }
        let mut h_non_fn = FingerprintBuilder::new();
        h_non_fn.update(b"ZIL-TRANS-NONFN-V1\0");
        h_non_fn.update(&(visited.len() as u64).to_le_bytes());
        let mut h_text = FingerprintBuilder::new();
        h_text.update(b"ZIL-TRANS-TEXT-V1\0");
        h_text.update(&(visited.len() as u64).to_le_bytes());
        for p in visited {
            if let Some(rec) = modules.get(p) {
                hash_bytes(&mut h_non_fn, p);
                h_non_fn.update(&rec.non_fn_items_fp.0);
                h_non_fn.update(&[u8::from(rec.has_comptime)]);
                hash_bytes(&mut h_text, p);
                h_text.update(&rec.text_fp.0);
                h_text.update(&rec.coherence_fp.0);
            }
        }
        non_fn_out.insert(path.clone(), h_non_fn.digest());
        text_out.insert(path.clone(), h_text.digest());
    }
    (non_fn_out, text_out)
}

/// Builds the current compilation's structural observed snapshot.
pub(crate) fn build_current_observed_program<'a>(
    modules: &'a [ModuleInput<'a>],
    items: &'a Items<'a>,
    ctx: &ObservedContext<'_>,
) -> CurrentObservedProgram<'a> {
    let mut mod_recs = BTreeMap::new();
    let mut mod_recs_by_idx: Vec<Arc<ModuleObservedRecord>> = Vec::with_capacity(modules.len());
    let mut mod_same_file: Vec<bool> = Vec::with_capacity(modules.len());
    for (i, m) in modules.iter().enumerate() {
        let file_id = ctx.file_ids.get(i).copied().unwrap_or(i as u32);
        let text_fp = ctx.text_fps.get(i).copied().unwrap_or(Fingerprint::ZERO);
        let coherence_fp = ctx
            .coherence_fps
            .get(i)
            .copied()
            .unwrap_or(Fingerprint::ZERO);
        let prev_mod = ctx.prev.and_then(|p| p.modules.get(&m.path));
        let same_file = prev_mod.is_some_and(|pm| pm.file_id == file_id && pm.text_fp == text_fp);
        let rec = build_module_observed_record(m, file_id, text_fp, coherence_fp, prev_mod);
        mod_same_file.push(same_file);
        mod_recs_by_idx.push(Arc::clone(&rec));
        mod_recs.insert(m.path.clone(), rec);
    }
    let (module_transitive_non_fn_fps, module_transitive_text_fps) =
        compute_transitive_module_fps(&mod_recs, ctx.prev);

    let mut member_attrs: HashMap<Span, (bool, &[ast::Attribute])> = HashMap::new();
    let mut member_attrs_loaded: Vec<bool> = vec![false; modules.len()];

    let mut fn_meta = Vec::with_capacity(items.fns.len());
    for fdecl in &items.fns {
        let mod_idx = fdecl.module.0 as usize;
        let mod_rec = mod_recs_by_idx.get(mod_idx);
        let mod_path: &'a str = modules.get(mod_idx).map(|m| m.path.as_str()).unwrap_or("");
        let bare_name: &'a str = fdecl.ast.name.as_str();
        let top_fn = if fdecl.role == FnRoleSpec::Normal && fdecl.self_ty.is_none() {
            mod_rec
                .and_then(|mr| mr.top_fns.get(bare_name))
                .filter(|tf| tf.spans.first().copied() == Some(fdecl.ast.span))
        } else {
            None
        };

        if let Some(tf) = top_fn {
            fn_meta.push(CurrentFnMeta {
                module_path: mod_path,
                bare_name,
                public: tf.public,
                is_top_level: true,
                is_generic_or_ct_or_inline: tf.is_generic_or_ct_or_inline,
                runtime_ast_fp: tf.runtime_ast_fp,
                deps: Arc::clone(&tf.deps),
                spans: Arc::clone(&tf.spans),
            });
        } else {
            let same_file = mod_same_file.get(mod_idx).copied().unwrap_or(false);
            let prev_fn = if same_file {
                ctx.prev.and_then(|p| p.fns.get(fdecl.name.as_str()))
            } else {
                None
            };
            if let Some(pf) = prev_fn {
                fn_meta.push(CurrentFnMeta {
                    module_path: mod_path,
                    bare_name,
                    public: pf.public,
                    is_top_level: false,
                    is_generic_or_ct_or_inline: pf.is_generic_or_ct_or_inline,
                    runtime_ast_fp: pf.runtime_ast_fp,
                    deps: Arc::clone(&pf.deps),
                    spans: Arc::clone(&pf.spans),
                });
            } else {
                if mod_idx < modules.len() && !member_attrs_loaded[mod_idx] {
                    member_attrs_loaded[mod_idx] = true;
                    for item in &modules[mod_idx].ast.items {
                        let members = match &item.kind {
                            ast::ItemKind::Impl(imp) => imp.members.as_slice(),
                            ast::ItemKind::Trait(tr) => tr.members.as_slice(),
                            ast::ItemKind::Aggregate(agg) => agg.methods.as_slice(),
                            ast::ItemKind::Import(_)
                            | ast::ItemKind::Function(_)
                            | ast::ItemKind::Enum(_)
                            | ast::ItemKind::TypeAlias(_)
                            | ast::ItemKind::Const(_)
                            | ast::ItemKind::Extern { .. }
                            | ast::ItemKind::Meta(_) => continue,
                        };
                        for m_item in members {
                            if let ast::ItemKind::Function(f) = &m_item.kind
                                && f.span != Span::default()
                            {
                                member_attrs
                                    .insert(f.span, (m_item.public, m_item.attributes.as_slice()));
                            }
                        }
                    }
                }
                let empty_imports = BTreeMap::new();
                let import_targets = mod_rec
                    .map(|mr| &mr.import_targets)
                    .unwrap_or(&empty_imports);
                let (m_pub, m_attrs) = member_attrs
                    .get(&fdecl.ast.span)
                    .copied()
                    .unwrap_or((false, &[]));
                let is_gci =
                    !fdecl.generics.is_empty() || fn_is_generic_or_ct_or_inline(fdecl.ast, m_attrs);
                let runtime_ast_fp = compute_fn_runtime_ast_fp(m_pub, m_attrs, fdecl.ast);
                let deps = Arc::new(extract_fn_observed_deps(fdecl.ast, import_targets));
                let spans: Arc<[Span]> = Arc::from(zil_syntax::print::collect_fn_spans(fdecl.ast));
                fn_meta.push(CurrentFnMeta {
                    module_path: mod_path,
                    bare_name,
                    public: m_pub,
                    is_top_level: false,
                    is_generic_or_ct_or_inline: is_gci,
                    runtime_ast_fp,
                    deps,
                    spans,
                });
            }
        }
    }

    CurrentObservedProgram {
        modules: mod_recs,
        mod_by_idx: mod_recs_by_idx,
        module_transitive_non_fn_fps,
        module_transitive_text_fps,
        fn_meta,
    }
}

struct ActiveSccGraph {
    scc_members: Vec<Vec<usize>>,
    scc_consumers: Vec<Vec<usize>>,
    scc_initially_dirty: Vec<bool>,
    scc_levels: Vec<Vec<usize>>,
}

/// Computes iterative Tarjan SCCs over all active (`Dirty ∪ TentativeReuse`)
/// non-CT, non-generic root functions, promoting every member of any SCC
/// containing a `Dirty` node to `Dirty`, and groups SCCs into strictly
/// bottom-up topological levels (`prod_level < cons_level`) so every producer
/// SCC is finalized before any consumer SCC evaluates.
fn compute_active_scc_graph(
    is_active: &[bool],
    status: &mut [FnReuseStatus],
    active_prods: &[Vec<usize>],
) -> ActiveSccGraph {
    let n = status.len();
    let mut index_counter = 0usize;
    let mut indices = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut call_stack: Vec<(usize, usize)> = Vec::new();
    let mut scc_members: Vec<Vec<usize>> = Vec::new();
    let mut fn_scc = vec![usize::MAX; n];

    for start in 0..n {
        if !is_active[start] || indices[start] != usize::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, next_edge)) = call_stack.last_mut() {
            let v = *v;
            if *next_edge < active_prods[v].len() {
                let w = active_prods[v][*next_edge];
                *next_edge += 1;
                if !is_active[w] {
                    continue;
                }
                if indices[w] == usize::MAX {
                    indices[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
                if lowlink[v] == indices[v] {
                    let cid = scc_members.len();
                    let mut comp = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        fn_scc[w] = cid;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    comp.sort_unstable();
                    scc_members.push(comp);
                }
            }
        }
    }

    let num_sccs = scc_members.len();
    let mut scc_initially_dirty = vec![false; num_sccs];
    for (cid, comp) in scc_members.iter().enumerate() {
        if comp
            .iter()
            .any(|&u| matches!(status[u], FnReuseStatus::Dirty))
        {
            scc_initially_dirty[cid] = true;
            for &u in comp {
                status[u] = FnReuseStatus::Dirty;
            }
        }
    }

    // Tarjan emits SCCs in reverse topological order of edge traversal: since edges
    // point `consumer -> producer`, every distinct producer SCC has `prod_cid < cid`.
    let mut scc_consumers: Vec<Vec<usize>> = vec![Vec::new(); num_sccs];
    let mut scc_level = vec![0usize; num_sccs];
    let mut max_level = 0usize;
    for (cid, comp) in scc_members.iter().enumerate() {
        let mut prod_cids: Vec<usize> = Vec::new();
        for &u in comp {
            for &p in &active_prods[u] {
                let pcid = fn_scc[p];
                if pcid != usize::MAX && pcid != cid {
                    prod_cids.push(pcid);
                }
            }
        }
        prod_cids.sort_unstable();
        prod_cids.dedup();
        let mut lvl = 0usize;
        for pcid in prod_cids {
            debug_assert!(
                pcid < cid,
                "Tarjan SCC condensation must emit producers before consumers"
            );
            scc_consumers[pcid].push(cid);
            lvl = lvl.max(scc_level[pcid] + 1);
        }
        scc_level[cid] = lvl;
        max_level = max_level.max(lvl);
    }
    for list in &mut scc_consumers {
        list.sort_unstable();
        list.dedup();
    }

    let mut scc_levels: Vec<Vec<usize>> = if num_sccs == 0 {
        Vec::new()
    } else {
        vec![Vec::new(); max_level + 1]
    };
    for (cid, &lvl) in scc_level.iter().enumerate() {
        scc_levels[lvl].push(cid);
    }

    ActiveSccGraph {
        scc_members,
        scc_consumers,
        scc_initially_dirty,
        scc_levels,
    }
}

/// Plans per-function reuse status, dirty generic templates, and topological SCC levels.
pub(crate) fn plan_observed_reuse(
    items: &Items<'_>,
    types: &Types,
    is_ct_flags: &[bool],
    curr: &CurrentObservedProgram<'_>,
    prev: &ObservedBaseline,
    prev_fn_recs: &[Option<&Arc<FnObservedRecord>>],
) -> ObservedPlan {
    let n = items.fns.len();
    let mut status = vec![FnReuseStatus::Dirty; n];
    let mut clean_closure = vec![false; n];
    let mut dirty_generic_fns: Vec<usize> = Vec::new();

    // Precompute per-module reuse prerequisites ONCE per module (O(|modules|)) instead
    // of repeating BTreeMap<String> lookups for every function in the program.
    struct ModPlanInfo<'a> {
        curr_mod: &'a Arc<ModuleObservedRecord>,
        prev_mod: Option<&'a Arc<ModuleObservedRecord>>,
        closure_unchanged: bool,
        non_fn_prereqs_ok: bool,
        sym_diff: BTreeSet<&'a str>,
    }
    let mut all_closures_unchanged = true;
    let mod_info: Vec<ModPlanInfo<'_>> = curr
        .mod_by_idx
        .iter()
        .map(|cm| {
            let mpath = cm.logical_path.as_str();
            let pm = prev.modules.get(mpath);
            let trans_text_eq = curr.module_transitive_text_fps.get(mpath)
                == prev.module_transitive_text_fps.get(mpath);
            let closure_unchanged = pm.is_some_and(|p| {
                cm.file_id == p.file_id && cm.coherence_fp == p.coherence_fp && trans_text_eq
            });
            if !closure_unchanged {
                all_closures_unchanged = false;
            }
            let non_fn_prereqs_ok = pm.is_some_and(|p| {
                !cm.has_comptime
                    && !p.has_comptime
                    && !cm.has_duplicate_fn_names
                    && !p.has_duplicate_fn_names
                    && cm.file_id == p.file_id
                    && cm.imports_fp == p.imports_fp
                    && cm.non_fn_items_fp == p.non_fn_items_fp
                    && cm.coherence_fp == p.coherence_fp
                    && curr.module_transitive_non_fn_fps.get(mpath)
                        == prev.module_transitive_non_fn_fps.get(mpath)
            });
            let mut sym_diff = BTreeSet::new();
            if !closure_unchanged && let Some(p) = pm {
                for name in cm.local_fn_names.symmetric_difference(&p.local_fn_names) {
                    sym_diff.insert(name.as_str());
                }
            }
            ModPlanInfo {
                curr_mod: cm,
                prev_mod: pm,
                closure_unchanged,
                non_fn_prereqs_ok,
                sym_diff,
            }
        })
        .collect();

    // Zero-overhead exact fast path when every module's transitive text & coherence
    // closure is identical to the previous baseline (e.g. resident no-op checks):
    // skip all call-graph hash maps, module visibility matrices, and fixed-point loops.
    if all_closures_unchanged {
        for (i, fdecl) in items.fns.iter().enumerate() {
            if is_ct_flags[i] || !fdecl.generics.is_empty() {
                continue;
            }
            if prev_fn_recs.get(i).copied().flatten().is_some() {
                status[i] = FnReuseStatus::ReuseImmediate(None);
                clean_closure[i] = true;
            }
        }
        return ObservedPlan {
            status,
            clean_closure,
            dirty_generic_fns,
            scc_members: Vec::new(),
            scc_consumers: Vec::new(),
            scc_initially_dirty: Vec::new(),
            scc_levels: Vec::new(),
        };
    }

    // Map `(module_path, bare_name) -> fidx` for all non-CT top-level functions
    // (including generics so generic-mediated edges `d -> g<X> -> t` preserve SCC
    // ordering; non-generic checks verify `items.fns[idx].generics.is_empty()`),
    // and `bare_method_name -> Vec<fidx>` for all `impl`/trait methods.
    let mut all_top_fn_index: HashMap<(&str, &str), usize> = HashMap::with_capacity(n);
    let mut curr_impl_methods_by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut any_generic_or_ct_or_inline = false;
    for (i, fdecl) in items.fns.iter().enumerate() {
        let meta = &curr.fn_meta[i];
        if !fdecl.generics.is_empty() || meta.is_generic_or_ct_or_inline {
            any_generic_or_ct_or_inline = true;
        }
        if meta.is_top_level && !is_ct_flags[i] {
            all_top_fn_index.insert((meta.module_path, meta.bare_name), i);
        } else if (!meta.is_top_level && !is_ct_flags[i]) || fdecl.self_ty.is_some() {
            curr_impl_methods_by_name
                .entry(meta.bare_name)
                .or_default()
                .push(i);
        }
    }

    let has_impl_methods = !curr_impl_methods_by_name.is_empty();
    let need_reaches_changed = has_impl_methods || any_generic_or_ct_or_inline;
    let num_mods = curr.mod_by_idx.len();

    // Only build module import visibility (`mod_can_see`) and inherent-impl locality
    // tables when the program actually defines `impl`/trait methods.
    let (mod_can_see, local_inherent_mod): (Vec<bool>, Vec<Option<usize>>) = if has_impl_methods {
        let mut mod_idx_by_path: HashMap<&str, usize> = HashMap::with_capacity(num_mods);
        for (idx, cm) in curr.mod_by_idx.iter().enumerate() {
            mod_idx_by_path.insert(cm.logical_path.as_str(), idx);
        }
        let mut vis = vec![false; num_mods * num_mods];
        let mut stack = Vec::with_capacity(num_mods);
        for start in 0..num_mods {
            let row = start * num_mods;
            vis[row + start] = true;
            stack.push(start);
            while let Some(cur) = stack.pop() {
                for tgt in curr.mod_by_idx[cur].import_targets.values() {
                    if let Some(&tidx) = mod_idx_by_path.get(tgt.as_str())
                        && !vis[row + tidx]
                    {
                        vis[row + tidx] = true;
                        stack.push(tidx);
                    }
                }
            }
        }
        let mut is_trait_impl_fn = vec![false; n];
        for timpl in &items.trait_impls {
            for &(_, fref) in &timpl.methods {
                if let Some(slot) = is_trait_impl_fn.get_mut(fref.0 as usize) {
                    *slot = true;
                }
            }
        }
        let local_mod = items
            .fns
            .iter()
            .enumerate()
            .map(|(i, fdecl)| {
                if is_trait_impl_fn[i] || !matches!(fdecl.role, FnRoleSpec::Normal) {
                    return None;
                }
                let self_ty = fdecl.self_ty?;
                if let TyData::Adt { adt: adt_ref, .. } = types.data(self_ty) {
                    let adt_mod = items.adts.get(adt_ref.0 as usize)?.module.0 as usize;
                    let fn_mod = fdecl.module.0 as usize;
                    (adt_mod == fn_mod && fn_mod < num_mods).then_some(fn_mod)
                } else {
                    None
                }
            })
            .collect();
        (vis, local_mod)
    } else {
        (Vec::new(), Vec::new())
    };

    let caller_can_see_impl = |caller_mod: usize, midx: usize| -> bool {
        match local_inherent_mod.get(midx).copied().flatten() {
            None => true,
            Some(owner_mod) => {
                caller_mod < num_mods && mod_can_see[caller_mod * num_mods + owner_mod]
            }
        }
    };

    // Only build canonical name index and backward change reachability when the
    // program contains `impl` methods or generic/inline/CT functions that consult it.
    let mut canon_fn_index: HashMap<&str, Option<usize>> = if need_reaches_changed {
        let mut map = HashMap::with_capacity(n);
        for (i, fdecl) in items.fns.iter().enumerate() {
            map.entry(fdecl.name.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(i));
        }
        map
    } else {
        HashMap::new()
    };

    let mut reaches_changed_fn = vec![false; if need_reaches_changed { n } else { 0 }];
    let mut any_drop_or_abandon_dirty = false;
    let mut fn_touches_dirty_impl = vec![false; if need_reaches_changed { n } else { 0 }];

    if need_reaches_changed {
        // Fail-closed function-level change seeds + backward reachability:
        // A function `i` is seeded in `reaches_changed_fn` if its own module fails
        // `non_fn_prereqs_ok` (which already hashes full bodies of all generic/trait/
        // inline/drop/abandon impls, structs, enums, traits, consts, and imports), or
        // its own AST/visibility/kind changed, or it uses unmodeled/CT features, or
        // any touched import/visibility/shadowing prerequisite changed.
        // Propagating backwards along all static call edges yields the exact conservative
        // set of functions (including generic/inline/trait-impl methods) that can possibly
        // observe any edit.
        for (i, fdecl) in items.fns.iter().enumerate() {
            let meta = &curr.fn_meta[i];
            let Some(minfo) = mod_info.get(fdecl.module.0 as usize) else {
                reaches_changed_fn[i] = true;
                continue;
            };
            if minfo.closure_unchanged {
                continue;
            }
            if is_ct_flags[i] || meta.deps.uses_unmodeled_feature {
                reaches_changed_fn[i] = true;
                continue;
            }
            if !minfo.non_fn_prereqs_ok {
                reaches_changed_fn[i] = true;
                continue;
            }
            let Some(prev_mod) = minfo.prev_mod else {
                reaches_changed_fn[i] = true;
                continue;
            };
            let curr_mod = minfo.curr_mod;

            // Check own AST / visibility / kind identity.
            let own_changed = if fdecl.generics.is_empty() {
                match prev_fn_recs.get(i).copied().flatten() {
                    Some(prev_fn) => {
                        prev_fn.deps.uses_unmodeled_feature
                            || meta.runtime_ast_fp != prev_fn.runtime_ast_fp
                            || meta.public != prev_fn.public
                            || meta.is_generic_or_ct_or_inline != prev_fn.is_generic_or_ct_or_inline
                    }
                    None => true,
                }
            } else if meta.is_top_level {
                match (
                    curr_mod.top_fns.get(meta.bare_name),
                    prev_mod.top_fns.get(meta.bare_name),
                ) {
                    (Some(cfn), Some(pfn)) => {
                        cfn.runtime_ast_fp != pfn.runtime_ast_fp
                            || cfn.public != pfn.public
                            || cfn.is_generic_or_ct_or_inline != pfn.is_generic_or_ct_or_inline
                    }
                    _ => true,
                }
            } else {
                // Generic / trait / inline impl method bodies are hashed in full inside
                // `non_fn_items_fp`, which matched via `minfo.non_fn_prereqs_ok` above.
                false
            };
            if own_changed {
                reaches_changed_fn[i] = true;
                continue;
            }

            // Shadowing check within own module.
            if !minfo.sym_diff.is_empty()
                && meta
                    .deps
                    .unqualified_idents
                    .iter()
                    .any(|id| minfo.sym_diff.contains(id.as_str()))
            {
                reaches_changed_fn[i] = true;
                continue;
            }

            // Touched imported modules' non-fn exports & comptime status.
            let mut import_prereq_changed = false;
            for tgt_mod in &meta.deps.imported_mods_touched {
                let (Some(cm), Some(pm)) = (curr.modules.get(tgt_mod), prev.modules.get(tgt_mod))
                else {
                    import_prereq_changed = true;
                    break;
                };
                let tgt_closure_unchanged = cm.file_id == pm.file_id
                    && cm.coherence_fp == pm.coherence_fp
                    && curr.module_transitive_text_fps.get(tgt_mod)
                        == prev.module_transitive_text_fps.get(tgt_mod);
                if cm.has_duplicate_fn_names
                    || pm.has_duplicate_fn_names
                    || (!tgt_closure_unchanged && (cm.has_comptime || pm.has_comptime))
                    || cm.non_fn_items_fp != pm.non_fn_items_fp
                    || curr.module_transitive_non_fn_fps.get(tgt_mod)
                        != prev.module_transitive_non_fn_fps.get(tgt_mod)
                {
                    import_prereq_changed = true;
                    break;
                }
            }
            if import_prereq_changed {
                reaches_changed_fn[i] = true;
                continue;
            }

            // Qualified symbol visibility flips or CT/unresolved targets.
            let mut read_prereq_changed = false;
            for (tgt_mod, sym) in &meta.deps.qualified_reads {
                let (Some(cm), Some(pm)) = (curr.modules.get(tgt_mod), prev.modules.get(tgt_mod))
                else {
                    read_prereq_changed = true;
                    break;
                };
                let prev_pub = pm.pub_fn_names.contains(sym);
                let curr_pub = cm.pub_fn_names.contains(sym);
                if prev_pub != curr_pub {
                    read_prereq_changed = true;
                    break;
                }
                if curr_pub && !all_top_fn_index.contains_key(&(tgt_mod.as_str(), sym.as_str())) {
                    read_prereq_changed = true;
                    break;
                }
            }
            if !read_prereq_changed {
                for ident in &meta.deps.unqualified_idents {
                    let curr_local = curr_mod.local_fn_names.contains(ident);
                    let prev_local = prev_mod.local_fn_names.contains(ident);
                    if curr_local != prev_local
                        || (curr_local
                            && !all_top_fn_index.contains_key(&(meta.module_path, ident.as_str())))
                    {
                        read_prereq_changed = true;
                        break;
                    }
                }
            }
            if read_prereq_changed {
                reaches_changed_fn[i] = true;
            }
        }

        // Backward fixed-point propagation over static call graph.
        if reaches_changed_fn.iter().any(|&c| c) {
            loop {
                let mut changed = false;
                for (i, meta) in curr.fn_meta.iter().enumerate() {
                    if reaches_changed_fn[i] {
                        continue;
                    }
                    let caller_mod = items.fns[i].module.0 as usize;
                    let use_exact_deps =
                        prev_fn_recs.get(i).copied().flatten().filter(|pf| {
                            pf.edges_complete && pf.runtime_ast_fp == meta.runtime_ast_fp
                        });
                    let hits_changed_callee = if let Some(pf) = use_exact_deps {
                        pf.resolved_fn_deps.iter().any(|dep| {
                            canon_fn_index
                                .get(dep.producer_name.as_str())
                                .copied()
                                .flatten()
                                .is_none_or(|c| reaches_changed_fn[c])
                        })
                    } else {
                        meta.deps.qualified_reads.iter().any(|(tgt_mod, sym)| {
                            all_top_fn_index
                                .get(&(tgt_mod.as_str(), sym.as_str()))
                                .is_some_and(|&c| reaches_changed_fn[c])
                        }) || meta.deps.unqualified_idents.iter().any(|ident| {
                            all_top_fn_index
                                .get(&(meta.module_path, ident.as_str()))
                                .is_some_and(|&c| reaches_changed_fn[c])
                        }) || meta.deps.method_calls.iter().any(|mname| {
                            curr_impl_methods_by_name
                                .get(mname.as_str())
                                .is_some_and(|cands| {
                                    cands.iter().any(|&c| {
                                        reaches_changed_fn[c] && caller_can_see_impl(caller_mod, c)
                                    })
                                })
                        })
                    };
                    if hits_changed_callee {
                        reaches_changed_fn[i] = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }

        // Precompute globally visible dirty `impl` methods (trait impls, Drop/Abandon,
        // or non-local inherent impls) that actually changed or can transitively reach
        // a changed function. Strictly local inherent-ADT impl methods (e.g. `app::IntegratedApp::new`)
        // cannot be called by untouched modules that do not transitively import `app`
        // and therefore never poison `ReuseImmediate(None)` in untouched stdlib modules.
        let mut dirty_global_impl_method_names: HashSet<&str> = HashSet::new();
        for (&mname, midxs) in &curr_impl_methods_by_name {
            for &midx in midxs {
                if reaches_changed_fn[midx] {
                    if local_inherent_mod[midx].is_none() {
                        dirty_global_impl_method_names.insert(mname);
                    }
                    if matches!(
                        items.fns[midx].role,
                        FnRoleSpec::Drop(_) | FnRoleSpec::Abandon(_)
                    ) {
                        any_drop_or_abandon_dirty = true;
                    }
                }
            }
        }

        if any_drop_or_abandon_dirty {
            fn_touches_dirty_impl.fill(true);
        } else if !dirty_global_impl_method_names.is_empty() {
            for (i, meta) in curr.fn_meta.iter().enumerate() {
                if !is_ct_flags[i]
                    && (meta.deps.uses_unmodeled_feature
                        || meta
                            .deps
                            .method_calls
                            .iter()
                            .any(|m| dirty_global_impl_method_names.contains(m.as_str())))
                {
                    fn_touches_dirty_impl[i] = true;
                }
            }
            // Propagate backwards through ALL non-CT callees (both concrete and generic
            // top-level functions and `impl` methods) so multi-hop callers in untouched
            // modules that do not import a sibling `impl` module skip `ReuseImmediate(None)`
            // and participate in `TentativeReuse` early cutoff instead.
            loop {
                let mut changed = false;
                for (i, meta) in curr.fn_meta.iter().enumerate() {
                    if is_ct_flags[i] || fn_touches_dirty_impl[i] {
                        continue;
                    }
                    let caller_mod = items.fns[i].module.0 as usize;
                    let hits_dirty_callee =
                        meta.deps.qualified_reads.iter().any(|(tgt_mod, sym)| {
                            all_top_fn_index
                                .get(&(tgt_mod.as_str(), sym.as_str()))
                                .is_some_and(|&c| fn_touches_dirty_impl[c])
                        }) || meta.deps.unqualified_idents.iter().any(|ident| {
                            all_top_fn_index
                                .get(&(meta.module_path, ident.as_str()))
                                .is_some_and(|&c| fn_touches_dirty_impl[c])
                        }) || meta.deps.method_calls.iter().any(|mname| {
                            curr_impl_methods_by_name
                                .get(mname.as_str())
                                .is_some_and(|cands| {
                                    cands.iter().any(|&c| {
                                        fn_touches_dirty_impl[c]
                                            && caller_can_see_impl(caller_mod, c)
                                    })
                                })
                        });
                    if hits_dirty_callee {
                        fn_touches_dirty_impl[i] = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
    }

    // Pending dependency edges `(consumer_fidx -> vec![producer_fidx])` for tentative nodes.
    let mut pending_edges: Vec<(usize, Vec<usize>)> = Vec::new();

    for (i, fdecl) in items.fns.iter().enumerate() {
        if is_ct_flags[i] {
            continue;
        }
        let meta = &curr.fn_meta[i];
        let blocked_by_dirty_impl = fn_touches_dirty_impl.get(i).copied().unwrap_or(false);
        let Some(minfo) = mod_info.get(fdecl.module.0 as usize) else {
            if !fdecl.generics.is_empty() {
                dirty_generic_fns.push(i);
            }
            continue;
        };

        if !fdecl.generics.is_empty() {
            // Uninstantiated generic functions whose own AST/non-fn context changed or
            // that can transitively reach a changed function/impl method must still be
            // typechecked so errors in uncalled generics are never silently skipped,
            // while unaffected generics stay lazy for Phase C on-demand recovery.
            if reaches_changed_fn[i] || blocked_by_dirty_impl {
                dirty_generic_fns.push(i);
            }
            continue;
        }

        let Some(prev_fn) = prev_fn_recs.get(i).copied().flatten() else {
            continue;
        };

        // Exact fast path: untouched module whose entire transitive import closure
        // has unchanged file text and unchanged coherence buckets, and is not affected
        // by any non-imported cross-module `impl` body edit.
        if !blocked_by_dirty_impl && minfo.closure_unchanged {
            status[i] = FnReuseStatus::ReuseImmediate(None);
            clean_closure[i] = true;
            continue;
        }

        // Fail closed when any `Drop`/`Abandon` impl body changed (implicit call sites).
        if any_drop_or_abandon_dirty || !minfo.non_fn_prereqs_ok {
            continue;
        }
        let curr_mod = minfo.curr_mod;
        let Some(prev_mod) = minfo.prev_mod else {
            continue;
        };

        // Own AST & unmodeled-feature check.
        if meta.deps.uses_unmodeled_feature
            || prev_fn.deps.uses_unmodeled_feature
            || meta.runtime_ast_fp != prev_fn.runtime_ast_fp
            || meta.public != prev_fn.public
            || meta.is_generic_or_ct_or_inline
            || prev_fn.is_generic_or_ct_or_inline
        {
            continue;
        }

        // Shadowing check: if any top-level function was added/removed/renamed in
        // this module whose name appears in this function's unqualified identifiers,
        // invalidate conservatively!
        if !minfo.sym_diff.is_empty()
            && meta
                .deps
                .unqualified_idents
                .iter()
                .any(|id| minfo.sym_diff.contains(id.as_str()))
        {
            continue;
        }

        // Span remap: `None` when file text or function spans are byte-identical;
        // fail-closed 1-to-1 bijection when this function's own file was shifted.
        let span_remap = if curr_mod.text_fp == prev_mod.text_fp
            || prev_fn.spans.as_ref() == meta.spans.as_ref()
        {
            None
        } else {
            match FnSpanRemap::build(&prev_fn.spans, &meta.spans) {
                Some(sr) => Some(sr),
                None => continue,
            }
        };

        // Check every observed dependency edge:
        // 1) Touched imported modules' non-fn exports & comptime status.
        let mut must_be_dirty = false;
        let mut watched_producers: Vec<usize> = Vec::new();
        for tgt_mod in &meta.deps.imported_mods_touched {
            let (Some(cm), Some(pm)) = (curr.modules.get(tgt_mod), prev.modules.get(tgt_mod))
            else {
                must_be_dirty = true;
                break;
            };
            let tgt_closure_unchanged = cm.file_id == pm.file_id
                && cm.coherence_fp == pm.coherence_fp
                && curr.module_transitive_text_fps.get(tgt_mod)
                    == prev.module_transitive_text_fps.get(tgt_mod);
            if cm.has_duplicate_fn_names
                || pm.has_duplicate_fn_names
                || (!tgt_closure_unchanged && (cm.has_comptime || pm.has_comptime))
                || cm.non_fn_items_fp != pm.non_fn_items_fp
                || curr.module_transitive_non_fn_fps.get(tgt_mod)
                    != prev.module_transitive_non_fn_fps.get(tgt_mod)
            {
                must_be_dirty = true;
                break;
            }
        }
        if must_be_dirty {
            continue;
        }

        // 2) Qualified symbol reads `(tgt_mod, sym)` — handles both positive & negative lookups!
        for (tgt_mod, sym) in &meta.deps.qualified_reads {
            let (Some(cm), Some(pm)) = (curr.modules.get(tgt_mod), prev.modules.get(tgt_mod))
            else {
                must_be_dirty = true;
                break;
            };
            let prev_pub = pm.pub_fn_names.contains(sym);
            let curr_pub = cm.pub_fn_names.contains(sym);
            if prev_pub != curr_pub {
                // NameVisibility changed (added/removed/made private/public -> negative lookup flip!).
                must_be_dirty = true;
                break;
            }
            if !curr_pub {
                // Either a non-fn symbol (struct/enum/const, already checked via non_fn_items_fp)
                // or a negative lookup that remained absent in both revisions.
                continue;
            }
            let (Some(cfn), Some(pfn)) = (cm.top_fns.get(sym), pm.top_fns.get(sym)) else {
                must_be_dirty = true;
                break;
            };
            if cfn.is_generic_or_ct_or_inline || pfn.is_generic_or_ct_or_inline {
                // Generic, `#[inline]`, or CT callees expand into the caller and may
                // transitively call private/imported helpers. Fail closed unless the
                // callee is tracked and provably cannot reach any changed function.
                let callee_affected = all_top_fn_index
                    .get(&(tgt_mod.as_str(), sym.as_str()))
                    .is_none_or(|&g| {
                        reaches_changed_fn.get(g).copied().unwrap_or(true)
                            || fn_touches_dirty_impl.get(g).copied().unwrap_or(false)
                    });
                if cfn.runtime_ast_fp != pfn.runtime_ast_fp || callee_affected {
                    must_be_dirty = true;
                    break;
                }
                continue;
            }
            if let Some(&prod_idx) = all_top_fn_index
                .get(&(tgt_mod.as_str(), sym.as_str()))
                .filter(|&&idx| items.fns[idx].generics.is_empty())
            {
                watched_producers.push(prod_idx);
            } else {
                must_be_dirty = true;
                break;
            }
        }
        if must_be_dirty {
            continue;
        }

        // 3) Same-module function reads via `unqualified_idents`.
        for ident in &meta.deps.unqualified_idents {
            let curr_local = curr_mod.local_fn_names.contains(ident);
            let prev_local = prev_mod.local_fn_names.contains(ident);
            if curr_local != prev_local {
                must_be_dirty = true;
                break;
            }
            if !curr_local {
                continue;
            }
            let (Some(cfn), Some(pfn)) = (curr_mod.top_fns.get(ident), prev_mod.top_fns.get(ident))
            else {
                must_be_dirty = true;
                break;
            };
            if cfn.is_generic_or_ct_or_inline || pfn.is_generic_or_ct_or_inline {
                let callee_affected = all_top_fn_index
                    .get(&(meta.module_path, ident.as_str()))
                    .is_none_or(|&g| {
                        reaches_changed_fn.get(g).copied().unwrap_or(true)
                            || fn_touches_dirty_impl.get(g).copied().unwrap_or(false)
                    });
                if cfn.runtime_ast_fp != pfn.runtime_ast_fp || callee_affected {
                    must_be_dirty = true;
                    break;
                }
                continue;
            }
            if let Some(&prod_idx) = all_top_fn_index
                .get(&(meta.module_path, ident.as_str()))
                .filter(|&&idx| items.fns[idx].generics.is_empty())
            {
                if prod_idx != i {
                    watched_producers.push(prod_idx);
                }
            } else {
                // Fail closed if a local fn was excluded from `all_top_fn_index`
                // (e.g. a CT function whose `Type` parameter came via a type alias).
                must_be_dirty = true;
                break;
            }
        }
        if must_be_dirty {
            continue;
        }

        // 4) Method / member reads matching `impl` methods:
        //    When `prev_fn.edges_complete` is true (verified exact Body IR call edges
        //    with unchanged AST, imports, non-fn items, and coherence), watch ONLY
        //    the exact resolved impl producers so unrelated same-name methods (e.g.
        //    `Rect::new` vs `IntegratedApp::new`) never cross-contaminate. Otherwise
        //    fall back to visibility-scoped bare-name matching.
        let caller_mod = fdecl.module.0 as usize;
        if has_impl_methods || !meta.deps.method_calls.is_empty() {
            if prev_fn.edges_complete {
                if canon_fn_index.is_empty() {
                    canon_fn_index.reserve(n);
                    for (idx, decl) in items.fns.iter().enumerate() {
                        canon_fn_index
                            .entry(decl.name.as_str())
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(idx));
                    }
                }
                for dep in &prev_fn.resolved_fn_deps {
                    let Some(midx) = canon_fn_index
                        .get(dep.producer_name.as_str())
                        .copied()
                        .flatten()
                    else {
                        must_be_dirty = true;
                        break;
                    };
                    if midx == i || curr.fn_meta[midx].is_top_level {
                        continue;
                    }
                    let mdecl = &items.fns[midx];
                    let mmeta = &curr.fn_meta[midx];
                    if !mdecl.generics.is_empty()
                        || is_ct_flags[midx]
                        || mmeta.is_generic_or_ct_or_inline
                    {
                        if reaches_changed_fn.get(midx).copied().unwrap_or(true)
                            || fn_touches_dirty_impl.get(midx).copied().unwrap_or(false)
                        {
                            must_be_dirty = true;
                            break;
                        }
                    } else {
                        watched_producers.push(midx);
                    }
                }
            } else {
                for mname in &meta.deps.method_calls {
                    let Some(cands) = curr_impl_methods_by_name.get(mname.as_str()) else {
                        continue;
                    };
                    for &midx in cands {
                        if midx == i || !caller_can_see_impl(caller_mod, midx) {
                            continue;
                        }
                        let mdecl = &items.fns[midx];
                        let mmeta = &curr.fn_meta[midx];
                        if !mdecl.generics.is_empty()
                            || is_ct_flags[midx]
                            || mmeta.is_generic_or_ct_or_inline
                        {
                            if reaches_changed_fn.get(midx).copied().unwrap_or(true)
                                || fn_touches_dirty_impl.get(midx).copied().unwrap_or(false)
                            {
                                must_be_dirty = true;
                                break;
                            }
                        } else {
                            watched_producers.push(midx);
                        }
                    }
                    if must_be_dirty {
                        break;
                    }
                }
            }
        }
        if must_be_dirty {
            continue;
        }

        watched_producers.sort_unstable();
        watched_producers.dedup();
        if watched_producers.is_empty() {
            status[i] = FnReuseStatus::ReuseImmediate(span_remap);
        } else {
            status[i] = FnReuseStatus::TentativeReuse(span_remap);
            pending_edges.push((i, watched_producers));
        }
    }

    // Refine `TentativeReuse`: any tentative node whose watched producers are ALL
    // `ReuseImmediate` (transitively) can be promoted to `ReuseImmediate` right now.
    let mut prod_of: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (cons, prods) in pending_edges {
        prod_of[cons] = prods;
    }

    loop {
        let mut promoted = false;
        for i in 0..n {
            if matches!(status[i], FnReuseStatus::TentativeReuse(_))
                && prod_of[i]
                    .iter()
                    .all(|&p| matches!(status[p], FnReuseStatus::ReuseImmediate(_)))
            {
                let old = std::mem::replace(&mut status[i], FnReuseStatus::Dirty);
                if let FnReuseStatus::TentativeReuse(sr) = old {
                    status[i] = FnReuseStatus::ReuseImmediate(sr);
                }
                promoted = true;
            }
        }
        if !promoted {
            break;
        }
    }

    // Build directed producer edges over all active (`Dirty ∪ TentativeReuse`)
    // non-CT, non-generic root functions for SCC condensation DAG level scheduling,
    // expanding transitively through non-CT generic functions (`d -> g<X> -> t`)
    // so generic-mediated call chains preserve bottom-up SCC ordering.
    let is_active: Vec<bool> = (0..n)
        .map(|i| {
            !is_ct_flags[i]
                && items.fns[i].generics.is_empty()
                && !matches!(status[i], FnReuseStatus::ReuseImmediate(_))
        })
        .collect();

    let mut active_prods: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, meta) in curr.fn_meta.iter().enumerate() {
        if !is_active[i] {
            continue;
        }
        let prods = &mut active_prods[i];
        let mut gen_stack: Vec<usize> = Vec::new();
        let mut visited_gen: HashSet<usize> = HashSet::new();
        let visit_target = |p: usize,
                            prods: &mut Vec<usize>,
                            gen_stack: &mut Vec<usize>,
                            visited_gen: &mut HashSet<usize>| {
            if p != i && is_active[p] {
                prods.push(p);
            } else if !is_ct_flags[p] && !items.fns[p].generics.is_empty() && visited_gen.insert(p)
            {
                gen_stack.push(p);
            }
        };

        if matches!(status[i], FnReuseStatus::TentativeReuse(_)) {
            for &p in &prod_of[i] {
                if p != i && is_active[p] {
                    prods.push(p);
                }
            }
            for (tgt_mod, sym) in &meta.deps.qualified_reads {
                if let Some(&g) = all_top_fn_index.get(&(tgt_mod.as_str(), sym.as_str()))
                    && !is_ct_flags[g]
                    && !items.fns[g].generics.is_empty()
                    && visited_gen.insert(g)
                {
                    gen_stack.push(g);
                }
            }
            for ident in &meta.deps.unqualified_idents {
                if let Some(&g) = all_top_fn_index.get(&(meta.module_path, ident.as_str()))
                    && !is_ct_flags[g]
                    && !items.fns[g].generics.is_empty()
                    && visited_gen.insert(g)
                {
                    gen_stack.push(g);
                }
            }
            for mname in &meta.deps.method_calls {
                if let Some(cands) = curr_impl_methods_by_name.get(mname.as_str()) {
                    for &g in cands {
                        if !is_ct_flags[g]
                            && !items.fns[g].generics.is_empty()
                            && visited_gen.insert(g)
                        {
                            gen_stack.push(g);
                        }
                    }
                }
            }
        } else {
            for (tgt_mod, sym) in &meta.deps.qualified_reads {
                if let Some(&p) = all_top_fn_index.get(&(tgt_mod.as_str(), sym.as_str())) {
                    visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                }
            }
            for ident in &meta.deps.unqualified_idents {
                if let Some(&p) = all_top_fn_index.get(&(meta.module_path, ident.as_str())) {
                    visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                }
            }
            for mname in &meta.deps.method_calls {
                if let Some(cands) = curr_impl_methods_by_name.get(mname.as_str()) {
                    for &p in cands {
                        visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                    }
                }
            }
        }

        while let Some(g) = gen_stack.pop() {
            let gmeta = &curr.fn_meta[g];
            for (tgt_mod, sym) in &gmeta.deps.qualified_reads {
                if let Some(&p) = all_top_fn_index.get(&(tgt_mod.as_str(), sym.as_str())) {
                    visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                }
            }
            for ident in &gmeta.deps.unqualified_idents {
                if let Some(&p) = all_top_fn_index.get(&(gmeta.module_path, ident.as_str())) {
                    visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                }
            }
            for mname in &gmeta.deps.method_calls {
                if let Some(cands) = curr_impl_methods_by_name.get(mname.as_str()) {
                    for &p in cands {
                        visit_target(p, prods, &mut gen_stack, &mut visited_gen);
                    }
                }
            }
        }

        prods.sort_unstable();
        prods.dedup();
    }

    let ActiveSccGraph {
        scc_members,
        scc_consumers,
        scc_initially_dirty,
        scc_levels,
    } = compute_active_scc_graph(&is_active, &mut status, &active_prods);

    ObservedPlan {
        status,
        clean_closure,
        scc_members,
        scc_consumers,
        scc_initially_dirty,
        scc_levels,
        dirty_generic_fns,
    }
}

// ---------------------------------------------------------------------------
// Canonical Signature & Semantic Effect Fingerprinting (Early-Cutoff Oracle)
// ---------------------------------------------------------------------------

fn hash_ir_dyn(
    h: &mut FingerprintBuilder,
    tys: &TyTable,
    def: DynId,
    visiting_adts: &mut Vec<AdtId>,
    visiting_dyns: &mut Vec<DynId>,
) {
    if let Some(pos) = visiting_dyns.iter().position(|&d| d == def) {
        h.update(b"DREC");
        h.update(&(pos as u64).to_le_bytes());
        return;
    }
    let Some(d) = tys.get_dyn(def) else {
        h.update(b"DUNK");
        return;
    };
    visiting_dyns.push(def);
    hash_bytes(h, &d.name);
    h.update(&(d.trait_args.len() as u64).to_le_bytes());
    for &t in &d.trait_args {
        hash_ir_ty(h, tys, t, visiting_adts, visiting_dyns);
    }
    h.update(&(d.slots.len() as u64).to_le_bytes());
    for slot in &d.slots {
        hash_bytes(h, &slot.name);
        hash_bytes(h, &format!("{:?}", slot.receiver));
        h.update(&[u8::from(slot.sync_only)]);
        h.update(&(slot.params.len() as u64).to_le_bytes());
        for &p in &slot.params {
            hash_ir_ty(h, tys, p, visiting_adts, visiting_dyns);
        }
        hash_ir_ty(h, tys, slot.result, visiting_adts, visiting_dyns);
        h.update(&(slot.scope_contracts.len() as u64).to_le_bytes());
        for sc in &slot.scope_contracts {
            hash_bytes(h, &format!("{sc:?}"));
        }
    }
    visiting_dyns.pop();
}

fn hash_ir_ty(
    h: &mut FingerprintBuilder,
    tys: &TyTable,
    ty: TyId,
    visiting_adts: &mut Vec<AdtId>,
    visiting_dyns: &mut Vec<DynId>,
) {
    let Some(kind) = tys.get(ty) else {
        h.update(b"UNK");
        return;
    };
    match kind {
        TyKind::Unit => h.update(b"U"),
        TyKind::Bool => h.update(b"B"),
        TyKind::Never => h.update(b"N"),
        TyKind::Int(i) => {
            h.update(b"I");
            hash_bytes(h, &format!("{i:?}"));
        }
        TyKind::Float(f) => {
            h.update(b"F");
            hash_bytes(h, &format!("{f:?}"));
        }
        TyKind::Adt { adt, args } => {
            h.update(b"ADT");
            if let Some(def) = tys.get_adt(*adt) {
                hash_bytes(h, &def.name);
                if let Some(pos) = visiting_adts.iter().position(|a| a == adt) {
                    h.update(b"REC");
                    h.update(&(pos as u64).to_le_bytes());
                } else {
                    visiting_adts.push(*adt);
                    h.update(&[
                        match def.kind {
                            zil_ir::body::AdtKind::Record => 0,
                            zil_ir::body::AdtKind::Enum => 1,
                        },
                        u8::from(def.user_drop),
                        u8::from(def.is_linear),
                        u8::from(def.not_send),
                        u8::from(def.not_share),
                    ]);
                    hash_bytes(h, &format!("{:?}", def.scope_addr));
                    h.update(&(def.type_params as u64).to_le_bytes());
                    h.update(&(def.region_params as u64).to_le_bytes());
                    h.update(&(def.variants.len() as u64).to_le_bytes());
                    for v in &def.variants {
                        hash_bytes(h, &v.name);
                        h.update(&(v.fields.len() as u64).to_le_bytes());
                        for f in &v.fields {
                            hash_bytes(h, &f.name);
                            hash_ir_ty(h, tys, f.ty, visiting_adts, visiting_dyns);
                        }
                    }
                    visiting_adts.pop();
                }
            }
            if let Some(ga) = tys.get_args(*args) {
                h.update(&(ga.tys.len() as u64).to_le_bytes());
                for &t in &ga.tys {
                    hash_ir_ty(h, tys, t, visiting_adts, visiting_dyns);
                }
                h.update(&(ga.regions.len() as u64).to_le_bytes());
                for r in &ga.regions {
                    hash_bytes(h, &format!("{r:?}"));
                }
            }
        }
        TyKind::Tuple(ts) => {
            h.update(b"TUP");
            h.update(&(ts.len() as u64).to_le_bytes());
            for &t in ts {
                hash_ir_ty(h, tys, t, visiting_adts, visiting_dyns);
            }
        }
        TyKind::Array { element, length } => {
            h.update(b"ARR");
            h.update(&(*length as u64).to_le_bytes());
            hash_ir_ty(h, tys, *element, visiting_adts, visiting_dyns);
        }
        TyKind::Slice(elem) => {
            h.update(b"SLC");
            hash_ir_ty(h, tys, *elem, visiting_adts, visiting_dyns);
        }
        TyKind::Ref {
            region,
            mutability,
            pointee,
        } => {
            h.update(b"REF");
            hash_bytes(h, &format!("{region:?}{mutability:?}"));
            hash_ir_ty(h, tys, *pointee, visiting_adts, visiting_dyns);
        }
        TyKind::RawPtr { write, pointee } => {
            h.update(b"RAW");
            h.update(&[u8::from(*write)]);
            hash_ir_ty(h, tys, *pointee, visiting_adts, visiting_dyns);
        }
        TyKind::ScopePtr {
            region,
            addr,
            pointee,
        } => {
            h.update(b"SCP");
            hash_bytes(h, &format!("{region:?}{addr:?}"));
            hash_ir_ty(h, tys, *pointee, visiting_adts, visiting_dyns);
        }
        TyKind::ErrorUnion { ok, err } => {
            h.update(b"ERR");
            hash_ir_ty(h, tys, *ok, visiting_adts, visiting_dyns);
            hash_ir_ty(h, tys, *err, visiting_adts, visiting_dyns);
        }
        TyKind::FnPtr { params, result } => {
            h.update(b"FNP");
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_ir_ty(h, tys, p, visiting_adts, visiting_dyns);
            }
            hash_ir_ty(h, tys, *result, visiting_adts, visiting_dyns);
        }
        TyKind::Closure { def, .. } => {
            h.update(b"CL");
            h.update(&(def.0 as u64).to_le_bytes());
        }
        TyKind::Dyn { def, regions } => {
            h.update(b"DYN");
            h.update(&(regions.len() as u64).to_le_bytes());
            for r in regions {
                hash_bytes(h, &format!("{r:?}"));
            }
            hash_ir_dyn(h, tys, *def, visiting_adts, visiting_dyns);
        }
        TyKind::BoxDyn {
            def,
            regions,
            context,
        } => {
            h.update(b"BDYN");
            h.update(&(regions.len() as u64).to_le_bytes());
            for r in regions {
                hash_bytes(h, &format!("{r:?}"));
            }
            match context {
                None => h.update(b"C0"),
                Some(c) => {
                    h.update(b"C1");
                    hash_ir_ty(h, tys, *c, visiting_adts, visiting_dyns);
                }
            }
            hash_ir_dyn(h, tys, *def, visiting_adts, visiting_dyns);
        }
        TyKind::Param(p) => {
            h.update(b"PRM");
            h.update(&(*p as u64).to_le_bytes());
        }
        TyKind::Opaque(o) => {
            h.update(b"OPQ");
            match o {
                zil_ir::body::OpaqueTy::Pool { element } => {
                    h.update(b"PL");
                    hash_ir_ty(h, tys, *element, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::Vec { element } => {
                    h.update(b"VC");
                    hash_ir_ty(h, tys, *element, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::VecIntoIter { element } => {
                    h.update(b"VI");
                    hash_ir_ty(h, tys, *element, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::Cell { inner } => {
                    h.update(b"CL");
                    hash_ir_ty(h, tys, *inner, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::Mutex { payload } => {
                    h.update(b"MX");
                    hash_ir_ty(h, tys, *payload, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::MutexGuard { region, payload } => {
                    h.update(b"MG");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *payload, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::ForeignCallback { params, result } => {
                    h.update(b"FC");
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        hash_ir_ty(h, tys, p, visiting_adts, visiting_dyns);
                    }
                    hash_ir_ty(h, tys, *result, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::AsyncTask { region, result } => {
                    h.update(b"AT");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *result, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::AsyncTaskReservation { region, result } => {
                    h.update(b"AR");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *result, visiting_adts, visiting_dyns);
                }
                zil_ir::body::OpaqueTy::ForeignHandle
                | zil_ir::body::OpaqueTy::CVoid
                | zil_ir::body::OpaqueTy::CWideString
                | zil_ir::body::OpaqueTy::SyncCell(_)
                | zil_ir::body::OpaqueTy::ScopeArena { .. }
                | zil_ir::body::OpaqueTy::PoolKey { .. }
                | zil_ir::body::OpaqueTy::AsyncTaskScope { .. }
                | zil_ir::body::OpaqueTy::AsyncTaskGroup
                | zil_ir::body::OpaqueTy::SerialExec => {
                    hash_bytes(h, &format!("{o:?}"));
                }
            }
        }
    }
}

fn hash_trait_bound(
    h: &mut FingerprintBuilder,
    items: &Items<'_>,
    types: &Types,
    bound: &TraitBound,
    visiting_adts: &mut Vec<AdtRef>,
    depth: usize,
) {
    hash_bytes(h, &items.trait_decl(bound.trait_ref).name);
    h.update(&(bound.trait_args.len() as u64).to_le_bytes());
    for &t in &bound.trait_args {
        hash_typeck_ty(h, items, types, t, visiting_adts, depth + 1);
    }
    h.update(&(bound.assoc_bindings.len() as u64).to_le_bytes());
    for (k, v) in &bound.assoc_bindings {
        hash_bytes(h, k);
        hash_typeck_ty(h, items, types, *v, visiting_adts, depth + 1);
    }
}

/// Exhaustively hashes a typeck-level [`Ty`], preserving distinctions erased in
/// Body IR (notably `TyData::FnPtr.{requires_trust, sync_only}`, `OpaqueReturn`,
/// `ImplCallable`, `Dyn`/`BoxDyn` trait args & assoc bindings, and `must_use`).
fn hash_typeck_ty(
    h: &mut FingerprintBuilder,
    items: &Items<'_>,
    types: &Types,
    ty: Ty,
    visiting_adts: &mut Vec<AdtRef>,
    depth: usize,
) {
    if depth > 24 {
        h.update(b"TDMAX");
        return;
    }
    let ty = types.shallow(ty);
    match types.data(ty) {
        TyData::Unit => h.update(b"TU"),
        TyData::Bool => h.update(b"TB"),
        TyData::Never => h.update(b"TN"),
        TyData::Int(i) => {
            h.update(b"TI");
            hash_bytes(h, &format!("{i:?}"));
        }
        TyData::Float(f) => {
            h.update(b"TF");
            hash_bytes(h, &format!("{f:?}"));
        }
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            h.update(b"TADT");
            let decl = items.adt(*adt);
            hash_bytes(h, &decl.name);
            match &decl.must_use {
                None => h.update(b"MU0"),
                Some(None) => h.update(b"MU1"),
                Some(Some(msg)) => {
                    h.update(b"MU2");
                    hash_bytes(h, msg);
                }
            }
            h.update(&(args.len() as u64).to_le_bytes());
            for &a in args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
            h.update(&(regions.len() as u64).to_le_bytes());
            for r in regions {
                hash_bytes(h, &format!("{r:?}"));
            }
            h.update(&(scope_addrs.len() as u64).to_le_bytes());
            for sa in scope_addrs {
                hash_bytes(h, &format!("{sa:?}"));
            }
            if let Some(pos) = visiting_adts.iter().position(|a| a == adt) {
                h.update(b"TREC");
                h.update(&(pos as u64).to_le_bytes());
            } else {
                visiting_adts.push(*adt);
                h.update(&(decl.variants.len() as u64).to_le_bytes());
                for v in &decl.variants {
                    hash_bytes(h, &v.name);
                    h.update(&(v.fields.len() as u64).to_le_bytes());
                    for f in &v.fields {
                        hash_bytes(h, &f.name);
                        hash_typeck_ty(h, items, types, f.ty, visiting_adts, depth + 1);
                    }
                }
                visiting_adts.pop();
            }
        }
        TyData::Tuple(ts) => {
            h.update(b"TTUP");
            h.update(&(ts.len() as u64).to_le_bytes());
            for &t in ts {
                hash_typeck_ty(h, items, types, t, visiting_adts, depth + 1);
            }
        }
        TyData::Union { members, dedup } => {
            h.update(b"TUNI");
            h.update(&[u8::from(*dedup)]);
            h.update(&(members.len() as u64).to_le_bytes());
            for &m in members {
                hash_typeck_ty(h, items, types, m, visiting_adts, depth + 1);
            }
        }
        TyData::Array { element, length } => {
            h.update(b"TARR");
            h.update(&(*length as u64).to_le_bytes());
            hash_typeck_ty(h, items, types, *element, visiting_adts, depth + 1);
        }
        TyData::ArrayConst { element, length } => {
            h.update(b"TAC");
            hash_typeck_ty(h, items, types, *element, visiting_adts, depth + 1);
            hash_typeck_ty(h, items, types, *length, visiting_adts, depth + 1);
        }
        TyData::Slice(elem) => {
            h.update(b"TSLC");
            hash_typeck_ty(h, items, types, *elem, visiting_adts, depth + 1);
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            h.update(b"TREF");
            hash_bytes(h, &format!("{region:?}"));
            h.update(&[u8::from(*mutable)]);
            hash_typeck_ty(h, items, types, *pointee, visiting_adts, depth + 1);
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            h.update(b"TSCP");
            hash_bytes(h, &format!("{scope:?}{addr:?}"));
            hash_typeck_ty(h, items, types, *pointee, visiting_adts, depth + 1);
        }
        TyData::RawPtr { write, pointee } => {
            h.update(b"TRAW");
            h.update(&[u8::from(*write)]);
            hash_typeck_ty(h, items, types, *pointee, visiting_adts, depth + 1);
        }
        TyData::ErrorUnion { ok, err } => {
            h.update(b"TERR");
            hash_typeck_ty(h, items, types, *ok, visiting_adts, depth + 1);
            hash_typeck_ty(h, items, types, *err, visiting_adts, depth + 1);
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            h.update(b"TFNP");
            h.update(&[u8::from(*requires_trust), u8::from(*sync_only)]);
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
            }
            hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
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
            h.update(b"TCL");
            hash_bytes(h, &items.func(*owner).name);
            h.update(&id.0.to_le_bytes());
            hash_bytes(
                h,
                &format!("{kind:?}{owner_scope_addrs:?}{owner_scope_eq:?}"),
            );
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
            }
            hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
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
            h.update(b"TIC");
            hash_bytes(h, &items.func(*owner).name);
            hash_bytes(
                h,
                &format!("{kind:?}{owner_scope_addrs:?}{owner_scope_eq:?}"),
            );
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
            }
            hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
        }
        TyData::OpaqueReturn { owner, owner_args } => {
            h.update(b"TOR");
            hash_bytes(h, &items.func(*owner).name);
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => {
            h.update(b"TDYN");
            hash_bytes(h, &items.trait_decl(*trait_ref).name);
            h.update(&(trait_args.len() as u64).to_le_bytes());
            for &a in trait_args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
            hash_bytes(h, &format!("{trait_regions:?}"));
            h.update(&(assoc_bindings.len() as u64).to_le_bytes());
            for (k, v) in assoc_bindings {
                hash_bytes(h, k);
                hash_typeck_ty(h, items, types, *v, visiting_adts, depth + 1);
            }
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            h.update(b"TDC");
            hash_bytes(h, &format!("{kind:?}"));
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
            }
            hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => {
            h.update(b"TBDYN");
            hash_bytes(h, &items.trait_decl(*trait_ref).name);
            h.update(&(trait_args.len() as u64).to_le_bytes());
            for &a in trait_args {
                hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
            }
            hash_bytes(h, &format!("{trait_regions:?}"));
            h.update(&(assoc_bindings.len() as u64).to_le_bytes());
            for (k, v) in assoc_bindings {
                hash_bytes(h, k);
                hash_typeck_ty(h, items, types, *v, visiting_adts, depth + 1);
            }
            match context {
                None => h.update(b"C0"),
                Some(c) => {
                    h.update(b"C1");
                    hash_typeck_ty(h, items, types, *c, visiting_adts, depth + 1);
                }
            }
        }
        TyData::Opaque(ok) => {
            h.update(b"TOPQ");
            match ok {
                OpaqueKind::Mutex(t) => {
                    h.update(b"MX");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::MutexGuard(t) => {
                    h.update(b"MG");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::ForeignHandle => h.update(b"FH"),
                OpaqueKind::CVoid => h.update(b"CV"),
                OpaqueKind::ForeignCallback { params, result } => {
                    h.update(b"FC");
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
                    }
                    hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
                }
                OpaqueKind::SyncCell(k) => {
                    h.update(b"SC");
                    hash_bytes(h, &format!("{k:?}"));
                }
                OpaqueKind::ScopeArena(sa) => {
                    h.update(b"SA");
                    hash_bytes(h, &format!("{sa:?}"));
                }
                OpaqueKind::Pool(t) => {
                    h.update(b"PL");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::PoolKey(r) => {
                    h.update(b"PK");
                    hash_bytes(h, &format!("{r:?}"));
                }
                OpaqueKind::Cell(t) => {
                    h.update(b"CL");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::Vec(t) => {
                    h.update(b"VC");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::VecIntoIter(t) => {
                    h.update(b"VI");
                    hash_typeck_ty(h, items, types, *t, visiting_adts, depth + 1);
                }
                OpaqueKind::AsyncTaskScope(r) => {
                    h.update(b"TS");
                    hash_bytes(h, &format!("{r:?}"));
                }
                OpaqueKind::AsyncTask { region, result } => {
                    h.update(b"AT");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
                }
                OpaqueKind::AsyncTaskGroup => h.update(b"TG"),
                OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                } => {
                    h.update(b"TR");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_bytes(h, &items.func(*target_fn).name);
                    h.update(&(type_args.len() as u64).to_le_bytes());
                    for &a in type_args {
                        hash_typeck_ty(h, items, types, a, visiting_adts, depth + 1);
                    }
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        hash_typeck_ty(h, items, types, p, visiting_adts, depth + 1);
                    }
                    hash_typeck_ty(h, items, types, *result, visiting_adts, depth + 1);
                }
            }
        }
        TyData::Param(p) => {
            h.update(b"TP");
            h.update(&p.to_le_bytes());
        }
        TyData::SelfParam => h.update(b"TS"),
        TyData::Assoc {
            base,
            trait_ref,
            name,
        } => {
            h.update(b"TASS");
            hash_typeck_ty(h, items, types, *base, visiting_adts, depth + 1);
            if let Some(tr) = trait_ref {
                h.update(b"1");
                hash_bytes(h, &items.trait_decl(*tr).name);
            } else {
                h.update(b"0");
            }
            hash_bytes(h, name);
        }
        TyData::ConstParam(p) => {
            h.update(b"TCP");
            h.update(&p.to_le_bytes());
        }
        TyData::ConstU32(n) => {
            h.update(b"TCU");
            h.update(&n.to_le_bytes());
        }
        TyData::Type => h.update(b"TTYPE"),
        TyData::Var(_) => h.update(b"TVAR"),
        TyData::Error => h.update(b"TERROR"),
    }
}

/// Computes the canonical semantic **Signature** fingerprint of a root function.
pub(crate) fn compute_fn_sig_fp(
    fdecl: &FnDecl<'_>,
    meta: &CurrentFnMeta<'_>,
    items: &Items<'_>,
    types: &Types,
    sig: &FnSig,
    tys: &TyTable,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-FN-SIG-V2\0");
    h.update(&[
        u8::from(meta.public),
        u8::from(meta.is_generic_or_ct_or_inline),
        u8::from(fdecl.requires_trust),
        u8::from(fdecl.sync_only),
        u8::from(fdecl.opaque_return_bounds.is_some()),
    ]);
    hash_bytes(&mut h, &fdecl.name);
    h.update(&(fdecl.region_params.len() as u64).to_le_bytes());
    for rp in &fdecl.region_params {
        hash_bytes(&mut h, rp);
    }
    let mut visiting_typeck_adts = Vec::new();
    h.update(&(fdecl.params.len() as u64).to_le_bytes());
    for p in &fdecl.params {
        h.update(&[u8::from(p.mutable)]);
        hash_bytes(&mut h, &p.name);
        hash_typeck_ty(&mut h, items, types, p.ty, &mut visiting_typeck_adts, 0);
    }
    hash_typeck_ty(
        &mut h,
        items,
        types,
        fdecl.result,
        &mut visiting_typeck_adts,
        0,
    );
    if let Some(bounds) = &fdecl.opaque_return_bounds {
        h.update(&[
            u8::from(bounds.copy),
            u8::from(bounds.maybe_linear),
            u8::from(bounds.send),
            u8::from(bounds.share),
        ]);
        h.update(&(bounds.traits.len() as u64).to_le_bytes());
        for b in &bounds.traits {
            hash_trait_bound(&mut h, items, types, b, &mut visiting_typeck_adts, 0);
        }
        if let Some((kind, cparams, cres)) = &bounds.callable {
            h.update(b"CB1");
            hash_bytes(&mut h, &format!("{kind:?}"));
            h.update(&(cparams.len() as u64).to_le_bytes());
            for &cp in cparams {
                hash_typeck_ty(&mut h, items, types, cp, &mut visiting_typeck_adts, 0);
            }
            hash_typeck_ty(&mut h, items, types, *cres, &mut visiting_typeck_adts, 0);
        } else {
            h.update(b"CB0");
        }
    }
    h.update(&(fdecl.placing_scope_params.len() as u64).to_le_bytes());
    for &s in &fdecl.placing_scope_params {
        h.update(&s.to_le_bytes());
    }
    h.update(&(fdecl.task_scope_params.len() as u64).to_le_bytes());
    for &s in &fdecl.task_scope_params {
        h.update(&s.to_le_bytes());
    }
    match fdecl.result_scope_param {
        Some(r) => {
            h.update(b"1");
            h.update(&r.to_le_bytes());
        }
        None => h.update(b"0"),
    }
    match &fdecl.must_use {
        None => h.update(b"M0"),
        Some(None) => h.update(b"M1"),
        Some(Some(msg)) => {
            h.update(b"M2");
            hash_bytes(&mut h, msg);
        }
    }
    let mut visiting_adts = Vec::new();
    let mut visiting_dyns = Vec::new();
    h.update(&(sig.params.len() as u64).to_le_bytes());
    for &p in &sig.params {
        hash_ir_ty(&mut h, tys, p, &mut visiting_adts, &mut visiting_dyns);
    }
    hash_ir_ty(
        &mut h,
        tys,
        sig.result,
        &mut visiting_adts,
        &mut visiting_dyns,
    );
    h.update(&(sig.type_params as u64).to_le_bytes());
    h.update(&(sig.region_params as u64).to_le_bytes());
    match sig.role {
        FnRole::Normal => h.update(b"RN"),
        FnRole::Drop(adt) => {
            h.update(b"RD");
            if let Some(d) = tys.get_adt(adt) {
                hash_bytes(&mut h, &d.name);
            }
        }
        FnRole::Abandon(adt) => {
            h.update(b"RA");
            if let Some(d) = tys.get_adt(adt) {
                hash_bytes(&mut h, &d.name);
            }
        }
        FnRole::LinearMethod(adt) => {
            h.update(b"RL");
            if let Some(d) = tys.get_adt(adt) {
                hash_bytes(&mut h, &d.name);
            }
        }
        FnRole::DynSlotImpl { slot, .. } => {
            h.update(b"RS");
            h.update(&slot.to_le_bytes());
        }
    }
    hash_bytes(&mut h, &format!("{:?}", sig.resume_mode));
    h.update(&(sig.state_contracts.len() as u64).to_le_bytes());
    for sc in &sig.state_contracts {
        hash_bytes(&mut h, &format!("{sc:?}"));
    }
    h.digest()
}

fn ty_may_carry_address(tys: &TyTable, ty: TyId, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    let Some(kind) = tys.get(ty) else {
        return true;
    };
    match kind {
        TyKind::Unit | TyKind::Bool | TyKind::Never | TyKind::Int(_) | TyKind::Float(_) => false,
        TyKind::Ref { .. }
        | TyKind::RawPtr { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Param(_) => true,
        TyKind::Slice(e) | TyKind::Array { element: e, .. } => {
            ty_may_carry_address(tys, *e, depth + 1)
        }
        TyKind::Tuple(ts) => ts.iter().any(|&t| ty_may_carry_address(tys, t, depth + 1)),
        TyKind::ErrorUnion { ok, err } => {
            ty_may_carry_address(tys, *ok, depth + 1) || ty_may_carry_address(tys, *err, depth + 1)
        }
        TyKind::FnPtr { .. } => false,
        TyKind::Adt { adt, args } => {
            if let Some(ga) = tys.get_args(*args)
                && ga
                    .tys
                    .iter()
                    .any(|&t| ty_may_carry_address(tys, t, depth + 1))
            {
                return true;
            }
            if let Some(def) = tys.get_adt(*adt) {
                for v in &def.variants {
                    for f in &v.fields {
                        if ty_may_carry_address(tys, f.ty, depth + 1) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        TyKind::Opaque(o) => match o {
            zil_ir::body::OpaqueTy::Pool { element }
            | zil_ir::body::OpaqueTy::Vec { element }
            | zil_ir::body::OpaqueTy::VecIntoIter { element } => {
                ty_may_carry_address(tys, *element, depth + 1)
            }
            zil_ir::body::OpaqueTy::Cell { inner } => ty_may_carry_address(tys, *inner, depth + 1),
            zil_ir::body::OpaqueTy::Mutex { payload }
            | zil_ir::body::OpaqueTy::MutexGuard { payload, .. } => {
                ty_may_carry_address(tys, *payload, depth + 1)
            }
            zil_ir::body::OpaqueTy::AsyncTask { result, .. }
            | zil_ir::body::OpaqueTy::AsyncTaskReservation { result, .. } => {
                ty_may_carry_address(tys, *result, depth + 1)
            }
            zil_ir::body::OpaqueTy::ForeignHandle
            | zil_ir::body::OpaqueTy::CVoid
            | zil_ir::body::OpaqueTy::CWideString
            | zil_ir::body::OpaqueTy::SyncCell(_)
            | zil_ir::body::OpaqueTy::ScopeArena { .. }
            | zil_ir::body::OpaqueTy::PoolKey { .. }
            | zil_ir::body::OpaqueTy::AsyncTaskScope { .. }
            | zil_ir::body::OpaqueTy::AsyncTaskGroup
            | zil_ir::body::OpaqueTy::SerialExec
            | zil_ir::body::OpaqueTy::ForeignCallback { .. } => true,
        },
    }
}

fn ty_has_user_drop(tys: &TyTable, ty: TyId, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    let Some(kind) = tys.get(ty) else {
        return true;
    };
    match kind {
        TyKind::Unit
        | TyKind::Bool
        | TyKind::Never
        | TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::Ref { .. }
        | TyKind::RawPtr { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::FnPtr { .. } => false,
        TyKind::Dyn { .. } | TyKind::BoxDyn { .. } | TyKind::Closure { .. } | TyKind::Param(_) => {
            true
        }
        TyKind::Slice(e) | TyKind::Array { element: e, .. } => ty_has_user_drop(tys, *e, depth + 1),
        TyKind::Tuple(ts) => ts.iter().any(|&t| ty_has_user_drop(tys, t, depth + 1)),
        TyKind::ErrorUnion { ok, err } => {
            ty_has_user_drop(tys, *ok, depth + 1) || ty_has_user_drop(tys, *err, depth + 1)
        }
        TyKind::Adt { adt, args } => {
            if let Some(def) = tys.get_adt(*adt) {
                if def.user_drop {
                    return true;
                }
                for v in &def.variants {
                    for f in &v.fields {
                        if ty_has_user_drop(tys, f.ty, depth + 1) {
                            return true;
                        }
                    }
                }
            }
            if let Some(ga) = tys.get_args(*args)
                && ga.tys.iter().any(|&t| ty_has_user_drop(tys, t, depth + 1))
            {
                return true;
            }
            false
        }
        TyKind::Opaque(o) => match o {
            zil_ir::body::OpaqueTy::Pool { element }
            | zil_ir::body::OpaqueTy::Vec { element }
            | zil_ir::body::OpaqueTy::VecIntoIter { element } => {
                ty_has_user_drop(tys, *element, depth + 1)
            }
            zil_ir::body::OpaqueTy::Cell { inner } => ty_has_user_drop(tys, *inner, depth + 1),
            zil_ir::body::OpaqueTy::Mutex { payload }
            | zil_ir::body::OpaqueTy::MutexGuard { payload, .. } => {
                ty_has_user_drop(tys, *payload, depth + 1)
            }
            zil_ir::body::OpaqueTy::AsyncTask { result, .. }
            | zil_ir::body::OpaqueTy::AsyncTaskReservation { result, .. } => {
                ty_has_user_drop(tys, *result, depth + 1)
            }
            zil_ir::body::OpaqueTy::ForeignHandle
            | zil_ir::body::OpaqueTy::CVoid
            | zil_ir::body::OpaqueTy::CWideString
            | zil_ir::body::OpaqueTy::SyncCell(_)
            | zil_ir::body::OpaqueTy::ScopeArena { .. }
            | zil_ir::body::OpaqueTy::PoolKey { .. }
            | zil_ir::body::OpaqueTy::AsyncTaskScope { .. }
            | zil_ir::body::OpaqueTy::AsyncTaskGroup
            | zil_ir::body::OpaqueTy::SerialExec
            | zil_ir::body::OpaqueTy::ForeignCallback { .. } => false,
        },
    }
}

fn place_may_have_user_drop(module: &Module, body: &Body, place: &Place) -> bool {
    if place_writes_behind_deref(place) {
        return true;
    }
    match place.root {
        PlaceRoot::Local(l) => body
            .locals
            .get(l.index())
            .is_none_or(|d| ty_has_user_drop(&module.tys, d.ty, 0)),
        PlaceRoot::Capture(_) => true,
    }
}

fn ty_contains_opaque_return(types: &Types, ty: Ty, depth: usize) -> bool {
    if depth > 24 {
        return true;
    }
    match types.data(types.shallow(ty)) {
        TyData::OpaqueReturn { .. } | TyData::ImplCallable { .. } => true,
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
        TyData::Tuple(ts) | TyData::Union { members: ts, .. } => ts
            .iter()
            .any(|&t| ty_contains_opaque_return(types, t, depth + 1)),
        TyData::Array { element, .. }
        | TyData::Slice(element)
        | TyData::Ref {
            pointee: element, ..
        }
        | TyData::ScopePtr {
            pointee: element, ..
        }
        | TyData::RawPtr {
            pointee: element, ..
        } => ty_contains_opaque_return(types, *element, depth + 1),
        TyData::ArrayConst { element, length } => {
            ty_contains_opaque_return(types, *element, depth + 1)
                || ty_contains_opaque_return(types, *length, depth + 1)
        }
        TyData::ErrorUnion { ok, err } => {
            ty_contains_opaque_return(types, *ok, depth + 1)
                || ty_contains_opaque_return(types, *err, depth + 1)
        }
        TyData::Adt { args, .. } => args
            .iter()
            .any(|&a| ty_contains_opaque_return(types, a, depth + 1)),
        TyData::FnPtr { params, result, .. } | TyData::DynCallable { params, result, .. } => {
            params
                .iter()
                .any(|&p| ty_contains_opaque_return(types, p, depth + 1))
                || ty_contains_opaque_return(types, *result, depth + 1)
        }
        TyData::Closure {
            owner_args,
            params,
            result,
            ..
        } => {
            owner_args
                .iter()
                .any(|&a| ty_contains_opaque_return(types, a, depth + 1))
                || params
                    .iter()
                    .any(|&p| ty_contains_opaque_return(types, p, depth + 1))
                || ty_contains_opaque_return(types, *result, depth + 1)
        }
        TyData::Dyn {
            trait_args,
            assoc_bindings,
            ..
        } => {
            trait_args
                .iter()
                .any(|&a| ty_contains_opaque_return(types, a, depth + 1))
                || assoc_bindings
                    .iter()
                    .any(|(_, v)| ty_contains_opaque_return(types, *v, depth + 1))
        }
        TyData::BoxDyn {
            trait_args,
            assoc_bindings,
            context,
            ..
        } => {
            trait_args
                .iter()
                .any(|&a| ty_contains_opaque_return(types, a, depth + 1))
                || assoc_bindings
                    .iter()
                    .any(|(_, v)| ty_contains_opaque_return(types, *v, depth + 1))
                || context.is_some_and(|c| ty_contains_opaque_return(types, c, depth + 1))
        }
        TyData::Assoc { base, .. } => ty_contains_opaque_return(types, *base, depth + 1),
        TyData::Opaque(ok) => match ok {
            OpaqueKind::Mutex(t)
            | OpaqueKind::MutexGuard(t)
            | OpaqueKind::Pool(t)
            | OpaqueKind::Cell(t)
            | OpaqueKind::Vec(t)
            | OpaqueKind::VecIntoIter(t)
            | OpaqueKind::AsyncTask { result: t, .. } => {
                ty_contains_opaque_return(types, *t, depth + 1)
            }
            OpaqueKind::ForeignCallback { params, result } => {
                params
                    .iter()
                    .any(|&p| ty_contains_opaque_return(types, p, depth + 1))
                    || ty_contains_opaque_return(types, *result, depth + 1)
            }
            OpaqueKind::AsyncTaskReservation {
                type_args,
                params,
                result,
                ..
            } => {
                type_args
                    .iter()
                    .any(|&a| ty_contains_opaque_return(types, a, depth + 1))
                    || params
                        .iter()
                        .any(|&p| ty_contains_opaque_return(types, p, depth + 1))
                    || ty_contains_opaque_return(types, *result, depth + 1)
            }
            OpaqueKind::ForeignHandle
            | OpaqueKind::CVoid
            | OpaqueKind::SyncCell(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::PoolKey(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTaskGroup => false,
        },
    }
}

fn place_root_param_mask(place: &Place, deps: &[u64]) -> u64 {
    match place.root {
        PlaceRoot::Local(l) => deps.get(l.index()).copied().unwrap_or(0),
        PlaceRoot::Capture(_) => 0,
    }
}

fn operand_param_mask(op: &Operand, deps: &[u64]) -> u64 {
    match op {
        Operand::Copy(p) | Operand::Move(p) => place_root_param_mask(p, deps),
        Operand::Const(_) | Operand::Pooled(_) => 0,
    }
}

fn operand_ty_opt(body: &Body, op: &Operand) -> Option<TyId> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => {
            if !p.projections.is_empty() {
                return None;
            }
            match p.root {
                PlaceRoot::Local(l) => body.locals.get(l.index()).map(|d| d.ty),
                PlaceRoot::Capture(_) => None,
            }
        }
        Operand::Const(_) | Operand::Pooled(_) => None,
    }
}

fn place_writes_behind_deref(place: &Place) -> bool {
    place
        .projections
        .iter()
        .any(|pr| matches!(pr, Projection::Deref | Projection::CompactDeref(_)))
}

fn intrinsic_mutates_arg0(op: IntrinsicOp) -> bool {
    match op {
        IntrinsicOp::VecReserve
        | IntrinsicOp::VecPush
        | IntrinsicOp::VecTryPush
        | IntrinsicOp::VecPop
        | IntrinsicOp::VecTruncate
        | IntrinsicOp::VecIntoIterNext
        | IntrinsicOp::PoolPut
        | IntrinsicOp::PoolRemove
        | IntrinsicOp::CellSet
        | IntrinsicOp::CellReplace
        | IntrinsicOp::SyncStore
        | IntrinsicOp::SyncFetchAdd
        | IntrinsicOp::SyncCompareExchange
        | IntrinsicOp::SyncInit
        | IntrinsicOp::SyncStoreOrdered(_)
        | IntrinsicOp::SyncFetchAddOrdered(_)
        | IntrinsicOp::SyncExchangeOrdered(_)
        | IntrinsicOp::SyncCompareExchangeOrdered { .. }
        | IntrinsicOp::ScopeArenaReset
        | IntrinsicOp::ScopePlace { .. }
        | IntrinsicOp::ScopeTryPlace { .. }
        | IntrinsicOp::ScopeMergeCommit { .. }
        | IntrinsicOp::ScopeMergeRollback { .. } => true,
        IntrinsicOp::VecBorrow { mutability } | IntrinsicOp::VecSlice { mutability } => {
            mutability == zil_ir::body::Mutability::Exclusive
        }
        IntrinsicOp::PoolGet { mutability } => mutability == zil_ir::body::Mutability::Exclusive,
        IntrinsicOp::MutexCreate
        | IntrinsicOp::MutexLock
        | IntrinsicOp::MutexValue
        | IntrinsicOp::MutexUnlock
        | IntrinsicOp::SyncLoad
        | IntrinsicOp::BoxDynCreate
        | IntrinsicOp::ScopedCallback
        | IntrinsicOp::SyncLoadOrdered(_)
        | IntrinsicOp::CNull
        | IntrinsicOp::CCallback
        | IntrinsicOp::ScopeArenaNew { .. }
        | IntrinsicOp::PoolNew
        | IntrinsicOp::PoolLen
        | IntrinsicOp::ScopeMergeBegin { .. }
        | IntrinsicOp::CellNew
        | IntrinsicOp::CellGet
        | IntrinsicOp::YieldNow
        | IntrinsicOp::VecNew
        | IntrinsicOp::VecLen
        | IntrinsicOp::VecCapacity
        | IntrinsicOp::VecIntoIter
        | IntrinsicOp::VecIntoIterLen
        | IntrinsicOp::TaskScopeNew
        | IntrinsicOp::TaskScopeWait
        | IntrinsicOp::TaskScopeCancelWait
        | IntrinsicOp::GoSpawn
        | IntrinsicOp::TaskWait
        | IntrinsicOp::TaskCancel
        | IntrinsicOp::SelectRace
        | IntrinsicOp::AsyncIsCancelled
        | IntrinsicOp::TaskIsReady
        | IntrinsicOp::AsyncBlocking
        | IntrinsicOp::TaskGroupNew
        | IntrinsicOp::TaskGroupCapacity
        | IntrinsicOp::TaskGroupAvailable
        | IntrinsicOp::TaskTryReserve
        | IntrinsicOp::TaskReserveStart
        | IntrinsicOp::AsyncSleepUntil
        | IntrinsicOp::AsyncWaitI32
        | IntrinsicOp::AsyncWakeI32
        | IntrinsicOp::AsyncWaitI64
        | IntrinsicOp::AsyncWakeI64
        | IntrinsicOp::AsyncTaskScopeEpoch
        | IntrinsicOp::AsyncWaitTaskScope
        | IntrinsicOp::AsyncIoWait
        | IntrinsicOp::AsyncIoClose
        | IntrinsicOp::TryJoin
        | IntrinsicOp::SerialExecNew => false,
    }
}

fn intrinsic_stores_addr_in_arg0(op: IntrinsicOp) -> bool {
    matches!(
        op,
        IntrinsicOp::VecPush
            | IntrinsicOp::VecTryPush
            | IntrinsicOp::PoolPut
            | IntrinsicOp::CellSet
            | IntrinsicOp::CellReplace
            | IntrinsicOp::ScopePlace { .. }
            | IntrinsicOp::ScopeTryPlace { .. }
            | IntrinsicOp::ScopedCallback
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FieldMasks {
    Bottom,
    Known(Vec<u64>),
    Top,
}

fn join_field_masks(dst: &mut FieldMasks, src: &FieldMasks) -> bool {
    match (dst, src) {
        (_, FieldMasks::Bottom) => false,
        (FieldMasks::Top, _) => false,
        (d @ FieldMasks::Bottom, s) => {
            *d = s.clone();
            true
        }
        (FieldMasks::Known(a), FieldMasks::Known(b)) if a.len() == b.len() => {
            let mut changed = false;
            for (x, &y) in a.iter_mut().zip(b.iter()) {
                let m = *x | y;
                if m != *x {
                    *x = m;
                    changed = true;
                }
            }
            changed
        }
        (d, _) => {
            *d = FieldMasks::Top;
            true
        }
    }
}

fn param0_record_adt(module: &Module, func: &zil_ir::body::Function) -> Option<AdtId> {
    let p0_ty = func.sig.params.first().copied().or_else(|| {
        let p0 = func.body.params().next()?;
        func.body.locals.get(p0.index()).map(|d| d.ty)
    })?;
    let TyKind::Ref { pointee, .. } = module.tys.get(p0_ty)? else {
        return None;
    };
    let TyKind::Adt { adt, .. } = module.tys.get(*pointee)? else {
        return None;
    };
    match module.tys.get_adt(*adt)?.kind {
        AdtKind::Record => Some(*adt),
        AdtKind::Enum => None,
    }
}

fn place_access_writes(acc: PlaceAccess) -> bool {
    match acc {
        PlaceAccess::Copy
        | PlaceAccess::InspectLen
        | PlaceAccess::InspectTag
        | PlaceAccess::Borrow(Mutability::Shared)
        | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Shared) => false,
        PlaceAccess::AddrOf { write } => write,
        PlaceAccess::Move
        | PlaceAccess::Drop
        | PlaceAccess::Init
        | PlaceAccess::ReplaceInstance
        | PlaceAccess::Borrow(Mutability::Exclusive)
        | PlaceAccess::CallClosure(
            zil_ir::body::ClosureCallMode::Mut | zil_ir::body::ClosureCallMode::Once,
        ) => true,
    }
}

fn lookup_body_effect<'a>(
    fid: FnId,
    local: &'a HashMap<FnId, BodyEffectSummary>,
    seeded: &'a [Option<Arc<BodyEffectSummary>>],
) -> Option<&'a BodyEffectSummary> {
    local
        .get(&fid)
        .or_else(|| seeded.get(fid.index()).and_then(Option::as_deref))
}

/// Computes exact per-field receiver access footprint on param 0 matching
/// `zil_semantics`'s `compute_return_summaries` (single-def copy & reborrow
/// aliases, plus `inst.kind.accesses()` / `terminator.accesses()` /
/// `terminator.edge_accesses()`).
fn compute_exact_receiver_fields(
    module: &Module,
    func: &zil_ir::body::Function,
    local: &HashMap<FnId, BodyEffectSummary>,
    seeded: &[Option<Arc<BodyEffectSummary>>],
) -> Option<Vec<(u32, bool)>> {
    let adt = param0_record_adt(module, func)?;
    let body = &func.body;
    let p0 = body.params().next()?;

    let mut def_counts = vec![0u32; body.locals.len()];
    for block in &body.blocks {
        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, .. } => {
                    if let PlaceRoot::Local(l) = dest.root
                        && l.index() < def_counts.len()
                    {
                        def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                    }
                }
                InstructionKind::Replace { place, old, .. } => {
                    if let PlaceRoot::Local(l) = place.root
                        && l.index() < def_counts.len()
                    {
                        def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                    }
                    if old.index() < def_counts.len() {
                        def_counts[old.index()] = def_counts[old.index()].saturating_add(1);
                    }
                }
                InstructionKind::Swap { left, right } => {
                    for p in [left, right] {
                        if let PlaceRoot::Local(l) = p.root
                            && l.index() < def_counts.len()
                        {
                            def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                        }
                    }
                }
                InstructionKind::Drop { .. }
                | InstructionKind::Abandon { .. }
                | InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. }
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }
        if let Terminator::Call { dest, .. } = &block.terminator
            && let PlaceRoot::Local(l) = dest.root
            && l.index() < def_counts.len()
        {
            def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
        }
    }

    let mut aliases: HashSet<Local> = HashSet::new();
    let mut alias_defs: HashSet<(usize, usize)> = HashSet::new();
    aliases.insert(p0);
    let mut grew = true;
    while grew {
        grew = false;
        for (bi, block) in body.blocks.iter().enumerate() {
            for (ii, inst) in block.instructions.iter().enumerate() {
                let InstructionKind::Assign { dest, value } = &inst.kind else {
                    continue;
                };
                let Some(d) = dest.as_local() else {
                    continue;
                };
                if d.index() >= def_counts.len()
                    || def_counts[d.index()] != 1
                    || aliases.contains(&d)
                {
                    continue;
                }
                let is_alias = match value {
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                        p.as_local().is_some_and(|src| aliases.contains(&src))
                    }
                    Rvalue::Ref { place, .. } | Rvalue::Reserve { place, .. } => {
                        place.projections.len() == 1
                            && matches!(place.projections[0], Projection::Deref)
                            && matches!(place.root, PlaceRoot::Local(src) if aliases.contains(&src))
                    }
                    Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                    | Rvalue::SliceRef { .. }
                    | Rvalue::AddrOf { .. }
                    | Rvalue::PtrCast { .. }
                    | Rvalue::PtrAdd { .. }
                    | Rvalue::UnsizeDyn { .. }
                    | Rvalue::Aggregate { .. }
                    | Rvalue::ErrorUnion { .. }
                    | Rvalue::Unary { .. }
                    | Rvalue::Binary { .. }
                    | Rvalue::Convert { .. }
                    | Rvalue::Discriminant(_)
                    | Rvalue::ErrorArm(_)
                    | Rvalue::Len(_)
                    | Rvalue::FnRef(_)
                    | Rvalue::ForeignFnRef(_)
                    | Rvalue::StaticUtf(_) => false,
                };
                if is_alias {
                    aliases.insert(d);
                    alias_defs.insert((bi, ii));
                    grew = true;
                }
            }
        }
    }

    let mut fields: BTreeMap<u32, bool> = BTreeMap::new();
    for (bi, block) in body.blocks.iter().enumerate() {
        for (ii, inst) in block.instructions.iter().enumerate() {
            if alias_defs.contains(&(bi, ii)) {
                continue;
            }
            for acc in inst.kind.accesses() {
                let PlaceRoot::Local(r) = acc.place.root else {
                    continue;
                };
                if !aliases.contains(&r) {
                    continue;
                }
                if acc.place.projections.len() >= 2
                    && matches!(acc.place.projections[0], Projection::Deref)
                    && let Projection::Field(fref) = acc.place.projections[1]
                    && fref.adt == adt
                {
                    let entry = fields.entry(fref.field.0).or_insert(false);
                    *entry |= place_access_writes(acc.access);
                } else {
                    return None;
                }
            }
        }
        for acc in block.terminator.accesses() {
            let PlaceRoot::Local(r) = acc.place.root else {
                continue;
            };
            if !aliases.contains(&r) {
                continue;
            }
            if acc.place.projections.len() >= 2
                && matches!(acc.place.projections[0], Projection::Deref)
                && let Projection::Field(fref) = acc.place.projections[1]
                && fref.adt == adt
            {
                let entry = fields.entry(fref.field.0).or_insert(false);
                *entry |= place_access_writes(acc.access);
            } else if acc.place.projections.is_empty()
                && acc.role == OperandRole::Arg(0)
                && let Terminator::Call {
                    callee: Callee::Direct(g),
                    ..
                } = &block.terminator
                && module
                    .functions
                    .get(g.index())
                    .and_then(|gf| param0_record_adt(module, gf))
                    == Some(adt)
            {
                let csum = lookup_body_effect(*g, local, seeded)?;
                let cfields = csum.receiver_fields.as_ref()?;
                for &(fidx, w) in cfields {
                    let entry = fields.entry(fidx).or_insert(false);
                    *entry |= w;
                }
            } else {
                return None;
            }
        }
        for (kind, _) in block.terminator.edges() {
            for acc in block.terminator.edge_accesses(kind) {
                let PlaceRoot::Local(r) = acc.place.root else {
                    continue;
                };
                if !aliases.contains(&r) {
                    continue;
                }
                if acc.place.projections.len() >= 2
                    && matches!(acc.place.projections[0], Projection::Deref)
                    && let Projection::Field(fref) = acc.place.projections[1]
                    && fref.adt == adt
                {
                    let entry = fields.entry(fref.field.0).or_insert(false);
                    *entry |= place_access_writes(acc.access);
                } else {
                    return None;
                }
            }
        }
    }
    Some(fields.into_iter().collect())
}

/// Computes interprocedural [`BodyEffectSummary`] for `target_fn_ids` in `module`,
/// seeding any already-known summaries (e.g. from `ObservedBaseline` for reused callees).
pub(crate) fn compute_body_effect_summaries(
    module: &Module,
    target_fn_ids: &[FnId],
    seeded: &[Option<Arc<BodyEffectSummary>>],
) -> HashMap<FnId, BodyEffectSummary> {
    let mut local: HashMap<FnId, BodyEffectSummary> = HashMap::with_capacity(target_fn_ids.len());
    for &fid in target_fn_ids {
        local.entry(fid).or_insert_with(|| {
            if let Some(s) = seeded.get(fid.index()).and_then(Option::as_deref) {
                return s.clone();
            }
            let init_recv = module
                .functions
                .get(fid.index())
                .filter(|f| !f.body.blocks.is_empty())
                .and_then(|f| param0_record_adt(module, f))
                .map(|_| Vec::new());
            BodyEffectSummary {
                receiver_fields: init_recv,
                ..BodyEffectSummary::default()
            }
        });
    }

    // Iterate monotone fixpoint over target_fn_ids (bounded by lattice height).
    for _iter in 0..64 {
        let mut changed = false;
        for &fid in target_fn_ids {
            let Some(func) = module.functions.get(fid.index()) else {
                continue;
            };
            if func.body.blocks.is_empty() {
                continue;
            }
            let next = analyze_single_body_effects(module, func, &local, seeded);
            if local.get(&fid) != Some(&next) {
                local.insert(fid, next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    local
}

fn analyze_single_body_effects(
    module: &Module,
    func: &zil_ir::body::Function,
    local: &HashMap<FnId, BodyEffectSummary>,
    seeded: &[Option<Arc<BodyEffectSummary>>],
) -> BodyEffectSummary {
    let body = &func.body;
    let mut out = BodyEffectSummary {
        may_suspend_ir: body_contains_suspend(body),
        has_unmodeled_effect: body.param_count >= 64
            || body.closure.is_some()
            || !body.captures.is_empty(),
        ..BodyEffectSummary::default()
    };

    let mut deps: Vec<u64> = vec![0; body.locals.len()];
    for (p, slot) in deps
        .iter_mut()
        .enumerate()
        .take((body.param_count as usize).min(64))
    {
        *slot = 1u64 << p;
    }
    let mut local_fields: Vec<FieldMasks> = vec![FieldMasks::Bottom; body.locals.len()];
    let mut ret_fields = FieldMasks::Bottom;

    // Local flow fixpoint within the function body.
    for _ in 0..32 {
        let mut local_changed = false;
        for blk in &body.blocks {
            for inst in &blk.instructions {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
                        let is_bare_local_copy = dest.projections.is_empty()
                            && matches!(dest.root, PlaceRoot::Local(_))
                            && matches!(
                                value,
                                Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                                    if p.projections.is_empty() && matches!(p.root, PlaceRoot::Local(_))
                            );
                        let rhs_mask = match value {
                            Rvalue::Use(op)
                            | Rvalue::PtrCast { operand: op, .. }
                            | Rvalue::UnsizeDyn { operand: op, .. }
                            | Rvalue::ErrorUnion { value: op, .. }
                            | Rvalue::Unary { operand: op, .. }
                            | Rvalue::Convert { operand: op, .. } => {
                                if matches!(value, Rvalue::UnsizeDyn { .. }) {
                                    out.has_unmodeled_effect = true;
                                }
                                operand_param_mask(op, &deps)
                            }
                            Rvalue::Ref { place, .. }
                            | Rvalue::Reserve { place, .. }
                            | Rvalue::AddrOf { place, .. }
                            | Rvalue::SliceRef { place, .. } => place_root_param_mask(place, &deps),
                            Rvalue::Discriminant(p) | Rvalue::ErrorArm(p) | Rvalue::Len(p) => {
                                place_root_param_mask(p, &deps)
                            }
                            Rvalue::PtrAdd { ptr, count } => {
                                operand_param_mask(ptr, &deps) | operand_param_mask(count, &deps)
                            }
                            Rvalue::Binary { lhs, rhs, .. } => {
                                operand_param_mask(lhs, &deps) | operand_param_mask(rhs, &deps)
                            }
                            Rvalue::Aggregate { kind, operands } => {
                                if matches!(kind, AggregateKind::Closure { .. }) {
                                    out.has_unmodeled_effect = true;
                                }
                                let mut m = 0u64;
                                for o in operands {
                                    m |= operand_param_mask(o, &deps);
                                }
                                m
                            }
                            Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => 0,
                        };
                        if place_writes_behind_deref(dest) {
                            let target_mask = place_root_param_mask(dest, &deps);
                            out.mutating_params |= target_mask;
                            let stores_addr = match value {
                                Rvalue::Use(op) => operand_ty_opt(body, op)
                                    .is_none_or(|t| ty_may_carry_address(&module.tys, t, 0)),
                                Rvalue::Ref { .. }
                                | Rvalue::Reserve { .. }
                                | Rvalue::SliceRef { .. }
                                | Rvalue::AddrOf { .. }
                                | Rvalue::PtrCast { .. }
                                | Rvalue::PtrAdd { .. }
                                | Rvalue::UnsizeDyn { .. } => true,
                                Rvalue::Aggregate { .. } | Rvalue::ErrorUnion { .. } => true,
                                Rvalue::Unary { .. }
                                | Rvalue::Binary { .. }
                                | Rvalue::Convert { .. }
                                | Rvalue::Discriminant(_)
                                | Rvalue::ErrorArm(_)
                                | Rvalue::Len(_)
                                | Rvalue::FnRef(_)
                                | Rvalue::ForeignFnRef(_)
                                | Rvalue::StaticUtf(_) => false,
                            };
                            if stores_addr {
                                out.addr_store_params |= target_mask;
                            }
                            // Propagate indirect writes through dereferenced parameters into
                            // any local aliasing those parameter pointers.
                            if target_mask != 0 && rhs_mask != 0 {
                                for (k, slot) in deps.iter_mut().enumerate() {
                                    if (*slot & target_mask) != 0 {
                                        let merged = *slot | rhs_mask;
                                        if merged != *slot {
                                            *slot = merged;
                                            local_changed = true;
                                        }
                                        if join_field_masks(&mut local_fields[k], &FieldMasks::Top)
                                        {
                                            local_changed = true;
                                        }
                                    }
                                }
                            }
                        }
                        if let PlaceRoot::Local(l) = dest.root
                            && l.index() < deps.len()
                        {
                            let merged = deps[l.index()] | rhs_mask;
                            if merged != deps[l.index()] {
                                deps[l.index()] = merged;
                                local_changed = true;
                            }
                            if is_bare_local_copy
                                && let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                                && let PlaceRoot::Local(sl) = p.root
                            {
                                if sl.index() < local_fields.len() {
                                    let src_fm = local_fields[sl.index()].clone();
                                    if join_field_masks(&mut local_fields[l.index()], &src_fm) {
                                        local_changed = true;
                                    }
                                }
                            } else if dest.projections.is_empty() {
                                let new_fm = if let Rvalue::Aggregate { operands, .. } = value {
                                    FieldMasks::Known(
                                        operands
                                            .iter()
                                            .map(|o| operand_param_mask(o, &deps))
                                            .collect(),
                                    )
                                } else {
                                    FieldMasks::Top
                                };
                                if join_field_masks(&mut local_fields[l.index()], &new_fm) {
                                    local_changed = true;
                                }
                            } else if let [Projection::Field(fr)] = dest.projections.as_slice() {
                                let fidx = fr.field.0 as usize;
                                match &mut local_fields[l.index()] {
                                    FieldMasks::Known(vec) if fidx < vec.len() => {
                                        let m = vec[fidx] | rhs_mask;
                                        if m != vec[fidx] {
                                            vec[fidx] = m;
                                            local_changed = true;
                                        }
                                    }
                                    FieldMasks::Top => {}
                                    slot @ (FieldMasks::Bottom | FieldMasks::Known(_)) => {
                                        *slot = FieldMasks::Top;
                                        local_changed = true;
                                    }
                                }
                            } else if join_field_masks(
                                &mut local_fields[l.index()],
                                &FieldMasks::Top,
                            ) {
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::Replace { place, value, old } => {
                        let pmask = place_root_param_mask(place, &deps);
                        let vmask = operand_param_mask(value, &deps);
                        if place_writes_behind_deref(place) {
                            out.mutating_params |= pmask;
                            if operand_ty_opt(body, value)
                                .is_none_or(|t| ty_may_carry_address(&module.tys, t, 0))
                            {
                                out.addr_store_params |= pmask;
                            }
                        }
                        if old.index() < deps.len() {
                            let merged = deps[old.index()] | pmask;
                            if merged != deps[old.index()] {
                                deps[old.index()] = merged;
                                local_changed = true;
                            }
                            if join_field_masks(&mut local_fields[old.index()], &FieldMasks::Top) {
                                local_changed = true;
                            }
                        }
                        if let PlaceRoot::Local(l) = place.root
                            && l.index() < deps.len()
                        {
                            let merged = deps[l.index()] | vmask;
                            if merged != deps[l.index()] {
                                deps[l.index()] = merged;
                                local_changed = true;
                            }
                            if join_field_masks(&mut local_fields[l.index()], &FieldMasks::Top) {
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::Swap { left, right } => {
                        let lm = place_root_param_mask(left, &deps);
                        let rm = place_root_param_mask(right, &deps);
                        if place_writes_behind_deref(left) {
                            out.mutating_params |= lm;
                            out.addr_store_params |= lm;
                        }
                        if place_writes_behind_deref(right) {
                            out.mutating_params |= rm;
                            out.addr_store_params |= rm;
                        }
                        if let PlaceRoot::Local(l) = left.root
                            && l.index() < deps.len()
                        {
                            let merged = deps[l.index()] | rm;
                            if merged != deps[l.index()] {
                                deps[l.index()] = merged;
                                local_changed = true;
                            }
                            if join_field_masks(&mut local_fields[l.index()], &FieldMasks::Top) {
                                local_changed = true;
                            }
                        }
                        if let PlaceRoot::Local(r) = right.root
                            && r.index() < deps.len()
                        {
                            let merged = deps[r.index()] | lm;
                            if merged != deps[r.index()] {
                                deps[r.index()] = merged;
                                local_changed = true;
                            }
                            if join_field_masks(&mut local_fields[r.index()], &FieldMasks::Top) {
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                        if place_writes_behind_deref(place) {
                            out.mutating_params |= place_root_param_mask(place, &deps);
                        }
                        if place_may_have_user_drop(module, body, place) {
                            out.has_unmodeled_effect = true;
                        }
                    }
                    InstructionKind::SerialEnter { .. } => {
                        out.enters_serial_ir = true;
                    }
                    InstructionKind::RegisterDefer { .. } => {
                        out.has_unmodeled_effect = true;
                    }
                    InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialExit { .. } => {}
                }
            }
            match &blk.terminator {
                Terminator::Return { value } => {
                    out.return_param_mask |= operand_param_mask(value, &deps);
                    let src_fm = match value {
                        Operand::Copy(p) | Operand::Move(p) if p.projections.is_empty() => {
                            match p.root {
                                PlaceRoot::Local(sl) if sl.index() < local_fields.len() => {
                                    local_fields[sl.index()].clone()
                                }
                                PlaceRoot::Local(_) | PlaceRoot::Capture(_) => FieldMasks::Top,
                            }
                        }
                        Operand::Copy(_)
                        | Operand::Move(_)
                        | Operand::Const(_)
                        | Operand::Pooled(_) => FieldMasks::Top,
                    };
                    if join_field_masks(&mut ret_fields, &src_fm) {
                        local_changed = true;
                    }
                }
                Terminator::Call {
                    callee, args, dest, ..
                } => {
                    let arg_masks: Vec<u64> =
                        args.iter().map(|a| operand_param_mask(a, &deps)).collect();
                    let mut call_ret_fields = FieldMasks::Top;
                    let ret_mask = match callee {
                        Callee::Direct(cid) => {
                            if let Some(csum) = lookup_body_effect(*cid, local, seeded) {
                                if csum.may_suspend_ir {
                                    out.may_suspend_ir = true;
                                }
                                if csum.enters_serial_ir {
                                    out.enters_serial_ir = true;
                                }
                                if csum.has_unmodeled_effect {
                                    out.has_unmodeled_effect = true;
                                }
                                let mut rm = 0u64;
                                for (ai, &am) in arg_masks.iter().enumerate() {
                                    if ai < 64 {
                                        let bit = 1u64 << ai;
                                        if (csum.return_param_mask & bit) != 0 {
                                            rm |= am;
                                        }
                                        if (csum.mutating_params & bit) != 0 {
                                            out.mutating_params |= am;
                                        }
                                        if (csum.addr_store_params & bit) != 0 {
                                            out.addr_store_params |= am;
                                        }
                                    }
                                }
                                if let Some(cfms) = &csum.ret_field_param_masks {
                                    let mapped: Vec<u64> = cfms
                                        .iter()
                                        .map(|&fm| {
                                            let mut acc = 0u64;
                                            for (ai, &am) in arg_masks.iter().enumerate() {
                                                if ai < 64 && (fm & (1u64 << ai)) != 0 {
                                                    acc |= am;
                                                }
                                            }
                                            acc
                                        })
                                        .collect();
                                    call_ret_fields = FieldMasks::Known(mapped);
                                }
                                rm
                            } else {
                                out.has_unmodeled_effect = true;
                                arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                            }
                        }
                        Callee::Intrinsic(op) => {
                            if matches!(op, IntrinsicOp::SerialExecNew) {
                                out.enters_serial_ir = true;
                            }
                            if matches!(op, IntrinsicOp::ScopedCallback) {
                                out.has_unmodeled_effect = true;
                                for &am in &arg_masks {
                                    out.mutating_params |= am;
                                    out.addr_store_params |= am;
                                }
                            } else {
                                if intrinsic_mutates_arg0(*op)
                                    && let Some(&a0) = arg_masks.first()
                                {
                                    out.mutating_params |= a0;
                                }
                                if intrinsic_stores_addr_in_arg0(*op)
                                    && let Some(&a0) = arg_masks.first()
                                    && (args.len() < 2
                                        || args[1..].iter().any(|a| {
                                            operand_ty_opt(body, a).is_none_or(|t| {
                                                ty_may_carry_address(&module.tys, t, 0)
                                            })
                                        }))
                                {
                                    out.addr_store_params |= a0;
                                }
                            }
                            arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                        }
                        Callee::Indirect(_)
                        | Callee::Closure { .. }
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_) => {
                            out.has_unmodeled_effect = true;
                            for &am in &arg_masks {
                                out.mutating_params |= am;
                                out.addr_store_params |= am;
                            }
                            arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                        }
                    };
                    if place_writes_behind_deref(dest) {
                        let dm = place_root_param_mask(dest, &deps);
                        out.mutating_params |= dm;
                        out.addr_store_params |= dm;
                        out.has_unmodeled_effect = true;
                    }
                    if let PlaceRoot::Local(l) = dest.root
                        && l.index() < deps.len()
                    {
                        let merged = deps[l.index()] | ret_mask;
                        if merged != deps[l.index()] {
                            deps[l.index()] = merged;
                            local_changed = true;
                        }
                        let fm = if dest.projections.is_empty() {
                            call_ret_fields
                        } else {
                            FieldMasks::Top
                        };
                        if join_field_masks(&mut local_fields[l.index()], &fm) {
                            local_changed = true;
                        }
                    }
                }
                Terminator::Switch { .. }
                | Terminator::Assert { .. }
                | Terminator::Goto { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_) => {}
            }
        }
        if !local_changed {
            break;
        }
    }

    out.ret_field_param_masks = match ret_fields {
        FieldMasks::Known(v) => Some(v),
        FieldMasks::Bottom | FieldMasks::Top => None,
    };
    out.receiver_fields = compute_exact_receiver_fields(module, func, local, seeded);
    out
}

/// Computes the canonical semantic **Effects** fingerprint of a function.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_fn_effect_fp(
    fdecl: &FnDecl<'_>,
    meta: &CurrentFnMeta<'_>,
    types: &Types,
    susp: &ModuleSuspendSummary,
    fn_may_suspend: bool,
    domain_deps: &[EffectiveDomainBorrowDep],
    body_effects: &BodyEffectSummary,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-FN-EFFECT-V2\0");
    let enters_serial = susp.enters_serial(fdecl.ast) || body_effects.enters_serial_ir;
    let may_suspend = fn_may_suspend || susp.may_suspend(fdecl.ast) || body_effects.may_suspend_ir;
    h.update(&[
        u8::from(may_suspend),
        u8::from(enters_serial),
        u8::from(body_effects.has_unmodeled_effect),
    ]);
    // Polymorphic suspend conditions.
    let inv_params = susp.invoked_params(fdecl.ast);
    h.update(&(inv_params.len() as u64).to_le_bytes());
    for &p in inv_params {
        h.update(&(p as u64).to_le_bytes());
    }
    let inv_methods = susp.invoked_param_methods(fdecl.ast);
    h.update(&(inv_methods.len() as u64).to_le_bytes());
    for (p, m) in inv_methods {
        h.update(&(*p as u64).to_le_bytes());
        hash_bytes(&mut h, m);
    }
    // THIR domain borrow dependencies (covers cross-suspend borrows, domain params, opaque returns).
    h.update(&(domain_deps.len() as u64).to_le_bytes());
    for dep in domain_deps {
        hash_bytes(&mut h, &format!("{dep:?}"));
    }
    // Pure Body-IR interprocedural effects (return provenance, per-field masks,
    // mutation, addr store, receiver fields).
    h.update(&body_effects.return_param_mask.to_le_bytes());
    match &body_effects.ret_field_param_masks {
        None => h.update(b"RFMN"),
        Some(fms) => {
            h.update(b"RFMS");
            h.update(&(fms.len() as u64).to_le_bytes());
            for &m in fms {
                h.update(&m.to_le_bytes());
            }
        }
    }
    h.update(&body_effects.mutating_params.to_le_bytes());
    h.update(&body_effects.addr_store_params.to_le_bytes());
    match &body_effects.receiver_fields {
        None => h.update(b"RFN"),
        Some(fs) => {
            h.update(b"RFS");
            h.update(&(fs.len() as u64).to_le_bytes());
            for &(idx, write) in fs {
                h.update(&idx.to_le_bytes());
                h.update(&[u8::from(write)]);
            }
        }
    }
    // Fail-closed: if generic, inline, CT, nested opaque return, or unmodeled, fold exact AST fp
    // into `effect_fp` so downstream consumers NEVER cut off on unmodeled semantics.
    let has_opaque_ret = ty_contains_opaque_return(types, fdecl.result, 0);
    if meta.is_generic_or_ct_or_inline
        || meta.deps.uses_unmodeled_feature
        || body_effects.has_unmodeled_effect
        || has_opaque_ret
    {
        h.update(b"UNMODELED");
        h.update(&meta.runtime_ast_fp.0);
    }
    h.digest()
}

/// Converts AST suspend summary entries into `EffectiveSuspendCondition`s for
/// `ProgramDomainBorrowAnalysis::deps_for_fn`.
pub(crate) fn suspend_conditions_for_fn(
    fdecl: &FnDecl<'_>,
    susp: &ModuleSuspendSummary,
) -> Vec<EffectiveSuspendCondition> {
    let mut out = Vec::new();
    for &p in susp.invoked_params(fdecl.ast) {
        out.push(EffectiveSuspendCondition::CallableParam { param_index: p });
    }
    for (p, m) in susp.invoked_param_methods(fdecl.ast) {
        out.push(EffectiveSuspendCondition::TraitMethod {
            type_param: *p,
            trait_name: String::new(),
            method: m.clone(),
        });
    }
    out
}

/// Lookup index of all concrete root functions and `impl` methods in the current
/// program used by [`extract_resolved_fn_deps`] so `zil-typeck` produces one
/// authoritative set of resolved producer edges for graph publication.
pub(crate) struct ResolvedFnDepIndex<'a> {
    root_name_to_idx: HashMap<&'a str, usize>,
    impl_methods_by_name: HashMap<&'a str, Vec<usize>>,
}

impl<'a> ResolvedFnDepIndex<'a> {
    pub(crate) fn build(
        items: &'a Items<'a>,
        curr: &'a CurrentObservedProgram<'a>,
        root_fn_ids: &[Option<FnId>],
    ) -> Self {
        let mut root_name_to_idx: HashMap<&'a str, usize> = HashMap::with_capacity(items.fns.len());
        let mut impl_methods_by_name: HashMap<&'a str, Vec<usize>> = HashMap::new();
        for (i, fdecl) in items.fns.iter().enumerate() {
            if root_fn_ids.get(i).copied().flatten().is_some() {
                root_name_to_idx.insert(fdecl.name.as_str(), i);
            }
            if fdecl.self_ty.is_some() {
                impl_methods_by_name
                    .entry(curr.fn_meta[i].bare_name)
                    .or_default()
                    .push(i);
            }
        }
        Self {
            root_name_to_idx,
            impl_methods_by_name,
        }
    }
}

/// Extracts canonical resolved producer function dependencies and edge completeness
/// directly from the lowered IR body of `fn_id` combined with observed AST reads.
///
/// - Direct IR `Callee::Direct` / `Rvalue::FnRef` calls record exact resolved targets
///   (free functions, inherent `impl` methods, and trait `impl` methods).
/// - Syntactic top-level reads retain `#[inline]` / expanded callees even when the
///   inliner removes the call site.
/// - Any `method_calls` name without a direct IR target falls back conservatively to
///   matching `impl` candidates and marks `edges_complete = false` when ambiguous or
///   when indirect / `dyn` / closure / generic dispatch is present.
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_resolved_fn_deps<'a>(
    fidx: usize,
    fn_id: FnId,
    module: &Module,
    items: &'a Items<'a>,
    curr: &'a CurrentObservedProgram<'a>,
    root_fn_ids: &[Option<FnId>],
    index_slot: &mut Option<ResolvedFnDepIndex<'a>>,
) -> (Vec<ResolvedFnDep>, bool) {
    let meta = &curr.fn_meta[fidx];
    let mut edges_complete = !meta.deps.uses_unmodeled_feature;
    let mut by_producer: BTreeMap<String, ResolvedFnDep> = BTreeMap::new();
    let mut resolved_impl_method_bare_names: HashSet<&str> = HashSet::new();

    let mut add_producer = |target_idx: usize, conservative: bool| {
        if target_idx == fidx {
            return;
        }
        let tdecl = &items.fns[target_idx];
        let tmeta = &curr.fn_meta[target_idx];
        let entry = by_producer
            .entry(tdecl.name.clone())
            .or_insert_with(|| ResolvedFnDep {
                producer_name: tdecl.name.clone(),
                producer_module: tmeta.module_path.to_string(),
                observes_implementation: tmeta.is_generic_or_ct_or_inline,
                conservative,
            });
        entry.observes_implementation |= tmeta.is_generic_or_ct_or_inline;
        entry.conservative &= conservative;
    };

    // Pass A: Exact resolved direct calls, function-pointer references, and implicit
    // Drop / Abandon glue in Body IR.
    if let Some(ir_fn) = module.functions.get(fn_id.index()) {
        let body_cx = zil_ir::body::BodyCx {
            body: &ir_fn.body,
            tys: &module.tys,
        };
        let mut drop_fns: Vec<FnId> = Vec::new();
        let mut seen_drop_tys: HashSet<TyId> = HashSet::new();
        for block in &ir_fn.body.blocks {
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::Assign {
                        value: Rvalue::FnRef(cid),
                        ..
                    } => {
                        if *cid != fn_id
                            && let Some(cf) = module.functions.get(cid.index())
                        {
                            let idx = index_slot.get_or_insert_with(|| {
                                ResolvedFnDepIndex::build(items, curr, root_fn_ids)
                            });
                            if let Some(&tidx) = idx.root_name_to_idx.get(cf.name.as_str()) {
                                add_producer(tidx, false);
                                if items.fns[tidx].self_ty.is_some() {
                                    resolved_impl_method_bare_names
                                        .insert(curr.fn_meta[tidx].bare_name);
                                }
                            } else {
                                edges_complete = false;
                            }
                        }
                    }
                    InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                        let is_abandon = matches!(inst.kind, InstructionKind::Abandon { .. });
                        match zil_ir::body::type_place(place, &body_cx) {
                            Ok(pt) => {
                                drop_fns.clear();
                                seen_drop_tys.clear();
                                collect_drop_or_abandon_fns(
                                    module,
                                    pt.ty(),
                                    is_abandon,
                                    &mut drop_fns,
                                    &mut seen_drop_tys,
                                    &mut edges_complete,
                                );
                                for cid in &drop_fns {
                                    if *cid != fn_id
                                        && let Some(cf) = module.functions.get(cid.index())
                                    {
                                        let idx = index_slot.get_or_insert_with(|| {
                                            ResolvedFnDepIndex::build(items, curr, root_fn_ids)
                                        });
                                        if let Some(&tidx) =
                                            idx.root_name_to_idx.get(cf.name.as_str())
                                        {
                                            add_producer(tidx, false);
                                        } else {
                                            edges_complete = false;
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                edges_complete = false;
                            }
                        }
                    }
                    InstructionKind::Assign { .. }
                    | InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialEnter { .. }
                    | InstructionKind::SerialExit { .. }
                    | InstructionKind::RegisterDefer { .. } => {}
                }
            }
            match &block.terminator {
                Terminator::Call { callee, .. } => match callee {
                    Callee::Direct(cid) => {
                        if *cid != fn_id
                            && let Some(cf) = module.functions.get(cid.index())
                        {
                            let idx = index_slot.get_or_insert_with(|| {
                                ResolvedFnDepIndex::build(items, curr, root_fn_ids)
                            });
                            if let Some(&tidx) = idx.root_name_to_idx.get(cf.name.as_str()) {
                                add_producer(tidx, false);
                                if items.fns[tidx].self_ty.is_some() {
                                    resolved_impl_method_bare_names
                                        .insert(curr.fn_meta[tidx].bare_name);
                                }
                            } else {
                                edges_complete = false;
                            }
                        }
                    }
                    Callee::Indirect(_) | Callee::Closure { .. } | Callee::DynSlot { .. } => {
                        edges_complete = false;
                    }
                    Callee::Foreign(_) | Callee::Intrinsic(_) => {}
                },
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Assert { .. }
                | Terminator::Return { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_) => {}
            }
        }
    }

    // Pass B: Syntactic top-level reads (preserves `#[inline]` / expanded callees).
    for (tgt_mod, sym) in &meta.deps.qualified_reads {
        let canon = if tgt_mod.is_empty() {
            sym.clone()
        } else {
            format!("{tgt_mod}.{sym}")
        };
        let idx =
            index_slot.get_or_insert_with(|| ResolvedFnDepIndex::build(items, curr, root_fn_ids));
        if let Some(&tidx) = idx.root_name_to_idx.get(canon.as_str()) {
            add_producer(tidx, false);
        } else if curr
            .modules
            .get(tgt_mod)
            .is_some_and(|m| m.top_fns.contains_key(sym))
        {
            // Generic or CT top-level callee expands into this caller.
            edges_complete = false;
        }
    }
    if let Some(mrec) = curr.mod_by_idx.get(items.fns[fidx].module.0 as usize) {
        for ident in &meta.deps.unqualified_idents {
            if mrec.local_fn_names.contains(ident) {
                let canon = if meta.module_path.is_empty() {
                    ident.clone()
                } else {
                    format!("{}.{ident}", meta.module_path)
                };
                let idx = index_slot
                    .get_or_insert_with(|| ResolvedFnDepIndex::build(items, curr, root_fn_ids));
                if let Some(&tidx) = idx.root_name_to_idx.get(canon.as_str()) {
                    add_producer(tidx, false);
                } else if mrec.top_fns.contains_key(ident) {
                    edges_complete = false;
                }
            }
        }
    }

    // Pass C: Conservative candidate fallback for unresolved / dynamic / generic method calls.
    for mname in &meta.deps.method_calls {
        if resolved_impl_method_bare_names.contains(mname.as_str()) {
            continue;
        }
        let idx =
            index_slot.get_or_insert_with(|| ResolvedFnDepIndex::build(items, curr, root_fn_ids));
        if let Some(cands) = idx.impl_methods_by_name.get(mname.as_str()) {
            let mut concrete_count = 0usize;
            for &midx in cands {
                if idx
                    .root_name_to_idx
                    .contains_key(items.fns[midx].name.as_str())
                {
                    add_producer(midx, true);
                    concrete_count += 1;
                } else {
                    edges_complete = false;
                }
            }
            if concrete_count > 1 || (concrete_count > 0 && !edges_complete) {
                edges_complete = false;
            }
        }
    }

    (by_producer.into_values().collect(), edges_complete)
}

fn collect_drop_or_abandon_fns(
    module: &Module,
    ty: TyId,
    is_abandon: bool,
    out_fns: &mut Vec<FnId>,
    seen: &mut HashSet<TyId>,
    edges_complete: &mut bool,
) {
    if !seen.insert(ty) {
        return;
    }
    let Some(kind) = module.tys.get(ty) else {
        *edges_complete = false;
        return;
    };
    match kind {
        TyKind::Adt { adt, args } => {
            let Some(def) = module.tys.get_adt(*adt) else {
                *edges_complete = false;
                return;
            };
            // Matches `emit_cleanup_ptr`: a custom `impl Linear` `abandon(self)` takes
            // ownership by value and handles its own fields without auto-forwarding.
            if is_abandon && let Some(af) = module.abandon_fn(*adt) {
                out_fns.push(af);
                if def.type_params > 0 {
                    *edges_complete = false;
                }
                return;
            }
            if is_abandon && def.is_linear {
                *edges_complete = false;
            }
            if let Some(df) = module.drop_fn(*adt) {
                out_fns.push(df);
            } else if def.user_drop {
                *edges_complete = false;
            }
            if def.type_params > 0 && def.user_drop {
                *edges_complete = false;
            }
            for v in &def.variants {
                for f in &v.fields {
                    let sub_opt = if def.type_params == 0 && def.region_params == 0 {
                        Some(f.ty)
                    } else {
                        module.tys.subst_lookup(f.ty, *args)
                    };
                    if let Some(sub) = sub_opt {
                        collect_drop_or_abandon_fns(
                            module,
                            sub,
                            is_abandon,
                            out_fns,
                            seen,
                            edges_complete,
                        );
                    } else {
                        *edges_complete = false;
                    }
                }
            }
        }
        TyKind::Tuple(elems) => {
            for &elem in elems {
                collect_drop_or_abandon_fns(
                    module,
                    elem,
                    is_abandon,
                    out_fns,
                    seen,
                    edges_complete,
                );
            }
        }
        TyKind::Array { element, .. } | TyKind::Slice(element) => {
            collect_drop_or_abandon_fns(
                module,
                *element,
                is_abandon,
                out_fns,
                seen,
                edges_complete,
            );
        }
        TyKind::ErrorUnion { ok, err } => {
            collect_drop_or_abandon_fns(module, *ok, is_abandon, out_fns, seen, edges_complete);
            collect_drop_or_abandon_fns(module, *err, is_abandon, out_fns, seen, edges_complete);
        }
        TyKind::BoxDyn { .. }
        | TyKind::Dyn { .. }
        | TyKind::Closure { .. }
        | TyKind::Opaque(_)
        | TyKind::Param(_) => {
            *edges_complete = false;
        }
        TyKind::Unit
        | TyKind::Bool
        | TyKind::Never
        | TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::Ref { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::RawPtr { .. }
        | TyKind::FnPtr { .. } => {}
    }
}
