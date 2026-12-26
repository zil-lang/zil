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
use crate::items::{FnDecl, FnRoleSpec, Items};
use crate::suspend_summary::ModuleSuspendSummary;
use crate::ty::{TyData, Types};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use zil_base::{Fingerprint, FingerprintBuilder, NodeId, Span};
use zil_ir::body::{
    AdtId, AggregateKind, Body, Callee, FnId, FnRole, FnSig, InstructionKind, IntrinsicOp, Module,
    Operand, Place, PlaceRoot, Projection, Rvalue, Terminator, TyId, TyKind, TyTable,
};
use zil_syntax::ast;

/// Optional inputs enabling function-level observed-dependency tracking and
/// two-phase early-cutoff reuse in [`crate::lower_program_with_observed`].
pub struct ObservedContext<'b> {
    pub file_ids: &'b [u32],
    pub text_fps: &'b [Fingerprint],
    pub coherence_fps: &'b [Fingerprint],
    pub prev: Option<&'b ObservedBaseline>,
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
        if sp.start == 0 && sp.end == 0 && sp.file != self.prev_decl_span.file {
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
    /// Fail-closed flag when the function uses compile-time forms, closures,
    /// `dyn` trait objects, or unresolved constructs.
    pub uses_unmodeled_feature: bool,
}

/// Pure Body-IR interprocedural effect summary capturing parameter-to-return
/// borrow provenance, structural mutation, address stores, receiver field
/// accesses, suspension, and serial executor entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyEffectSummary {
    /// Parameter indices (`0..64`) whose value/borrow may flow into the return value.
    pub return_param_mask: u64,
    /// Parameter indices (`0..64`) whose target may be structurally mutated.
    pub mutating_params: u64,
    /// Parameter indices (`0..64`) through which an address-bearing value may be stored.
    pub addr_store_params: u64,
    /// Receiver field accesses `(field_idx, write)` on param 0 (`None` = whole/unknown).
    pub receiver_fields: Option<Vec<(u32, bool)>>,
    pub may_suspend_ir: bool,
    pub enters_serial_ir: bool,
    /// Fail-closed marker when the body exceeds 64 params or uses indirect/closure/dyn calls.
    pub has_unmodeled_effect: bool,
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
    pub spans: Vec<Span>,
    pub sig_fp: Fingerprint,
    pub effect_fp: Fingerprint,
    pub deps: FnObservedDeps,
    pub(crate) domain_summary: Option<BodyDomainSummary>,
    pub body_effects: BodyEffectSummary,
}

/// Per-top-level-function lightweight syntax record inside [`ModuleObservedRecord`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopFnSyntaxRecord {
    pub public: bool,
    pub is_generic_or_ct_or_inline: bool,
    pub runtime_ast_fp: Fingerprint,
    pub deps: FnObservedDeps,
    pub spans: Vec<Span>,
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
    /// Canonical hash of all non-top-level-function, non-`impl`, non-erased items
    /// (structs, enums, traits, type aliases, consts, externs, non-erased meta).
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
    pub modules: BTreeMap<String, ModuleObservedRecord>,
    pub module_transitive_non_fn_fps: BTreeMap<String, Fingerprint>,
    pub fns: BTreeMap<String, FnObservedRecord>,
}

/// Current-compilation structural snapshot built before function inference.
pub(crate) struct CurrentObservedProgram {
    pub(crate) modules: BTreeMap<String, ModuleObservedRecord>,
    pub(crate) module_transitive_non_fn_fps: BTreeMap<String, Fingerprint>,
    /// Per `items.fns[i]` metadata: `(is_top_level, public, is_generic_or_ct_or_inline, runtime_ast_fp, bare_name)`.
    pub(crate) fn_meta: Vec<CurrentFnMeta>,
}

#[derive(Clone, Debug)]
pub(crate) struct CurrentFnMeta {
    pub(crate) module_path: String,
    pub(crate) bare_name: String,
    pub(crate) public: bool,
    pub(crate) is_top_level: bool,
    pub(crate) is_generic_or_ct_or_inline: bool,
    pub(crate) runtime_ast_fp: Fingerprint,
    pub(crate) deps: FnObservedDeps,
    pub(crate) spans: Vec<Span>,
}

/// Initial classification of every `items.fns[i]` root function before Wave 0.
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

/// Planned reuse + reverse dependency edges among `items.fns`.
pub(crate) struct ObservedPlan {
    pub(crate) status: Vec<FnReuseStatus>,
    /// `consumers[producer_fidx]` lists all `TentativeReuse` functions observing `producer_fidx`.
    pub(crate) tentative_consumers: Vec<Vec<usize>>,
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
        h.update(&(a.arguments.len() as u64).to_le_bytes());
        for arg in &a.arguments {
            hash_expr_canonical(h, arg);
        }
    }
}

/// Span-invariant canonical hash of an attribute argument expression.
fn hash_expr_canonical(h: &mut FingerprintBuilder, e: &ast::Expr) {
    match &e.kind {
        ast::ExprKind::Literal(lit) => {
            h.update(b"LIT");
            match lit {
                ast::Literal::Integer(s) => {
                    h.update(b"I");
                    hash_bytes(h, s);
                }
                ast::Literal::Float(s) => {
                    h.update(b"F");
                    hash_bytes(h, s);
                }
                ast::Literal::Bool(b) => {
                    h.update(b"B");
                    h.update(&[u8::from(*b)]);
                }
                ast::Literal::Char(c) => {
                    h.update(b"C");
                    hash_bytes(h, c);
                }
                ast::Literal::ByteChar(c) => {
                    h.update(b"BC");
                    hash_bytes(h, c);
                }
                ast::Literal::String(s) => {
                    h.update(b"S");
                    hash_bytes(h, s);
                }
            }
        }
        ast::ExprKind::Name(n) => {
            h.update(b"NAM");
            hash_bytes(h, n);
        }
        ast::ExprKind::Group(inner) => hash_expr_canonical(h, inner),
        ast::ExprKind::Binary { op, left, right } => {
            h.update(b"BIN");
            hash_bytes(h, &format!("{op:?}"));
            hash_expr_canonical(h, left);
            hash_expr_canonical(h, right);
        }
        ast::ExprKind::Call { callee, arguments } => {
            h.update(b"CALL");
            hash_expr_canonical(h, callee);
            h.update(&(arguments.len() as u64).to_le_bytes());
            for a in arguments {
                h.update(&[u8::from(a.spread)]);
                hash_expr_canonical(h, &a.value);
            }
        }
        ast::ExprKind::Member { object, member } => {
            h.update(b"MEM");
            hash_expr_canonical(h, object);
            match member {
                ast::MemberName::Name(n) => hash_bytes(h, n),
                ast::MemberName::TupleIndex(i) => h.update(&i.to_le_bytes()),
                ast::MemberName::Constrained { name, .. } => hash_bytes(h, name),
            }
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            h.update(b"SEQ");
            h.update(&(xs.len() as u64).to_le_bytes());
            for x in xs {
                hash_expr_canonical(h, x);
            }
        }
        ast::ExprKind::ReceiverMember(n) => {
            h.update(b"RMEM");
            hash_bytes(h, n);
        }
        ast::ExprKind::Ascribed { value, .. }
        | ast::ExprKind::Not { expr: value }
        | ast::ExprKind::Neg { expr: value }
        | ast::ExprKind::Borrow { expr: value, .. }
        | ast::ExprKind::Deref { expr: value }
        | ast::ExprKind::NumericCast { expr: value, .. }
        | ast::ExprKind::Place { expr: value, .. }
        | ast::ExprKind::AddrOf { expr: value, .. }
        | ast::ExprKind::Propagate { expr: value }
        | ast::ExprKind::MetaEval(value)
        | ast::ExprKind::MetaSplice(value) => {
            h.update(b"UN");
            hash_expr_canonical(h, value);
        }
        ast::ExprKind::OptionalChain { expr, .. }
        | ast::ExprKind::Coalesce { expr, .. }
        | ast::ExprKind::Index { object: expr, .. }
        | ast::ExprKind::Slice { object: expr, .. }
        | ast::ExprKind::TypeApply { callee: expr, .. }
        | ast::ExprKind::ArrayRepeat { value: expr, .. }
        | ast::ExprKind::Pipeline { input: expr, .. }
        | ast::ExprKind::Match { value: expr, .. }
        | ast::ExprKind::Xor { left: expr, .. } => {
            h.update(b"CMP");
            hash_expr_canonical(h, expr);
        }
        ast::ExprKind::Record { .. }
        | ast::ExprKind::Closure { .. }
        | ast::ExprKind::If { .. }
        | ast::ExprKind::While { .. }
        | ast::ExprKind::For { .. }
        | ast::ExprKind::Loop { .. }
        | ast::ExprKind::Break { .. }
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::Return(_)
        | ast::ExprKind::Unsafe(_)
        | ast::ExprKind::Merge { .. }
        | ast::ExprKind::SyncBlock { .. }
        | ast::ExprKind::SerialBlock { .. }
        | ast::ExprKind::Go { .. }
        | ast::ExprKind::Select { .. }
        | ast::ExprKind::Block { .. }
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {
            h.update(b"OTHER");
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

fn compute_fn_runtime_ast_fp(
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
    match &f.body {
        ast::FunctionBody::Block(b) => visit_block_deps(b, import_targets, &mut out),
        ast::FunctionBody::Expression(e) => visit_expr_deps(e, import_targets, &mut out),
        ast::FunctionBody::Declaration => {}
    }
    out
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
        ast::TypeKind::Callable { params, result, .. }
        | ast::TypeKind::Function { params, result, .. }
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
        ast::ExprKind::Literal(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Continue(_) => {}
        ast::ExprKind::Name(n) => {
            out.unqualified_idents.insert(n.clone());
        }
        ast::ExprKind::Member { object, member } => {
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
                    ast::ChainStep::Member { member, .. } => {
                        if let ast::MemberName::Constrained { owner, .. } = member {
                            visit_ty_deps(owner, import_targets, out);
                        }
                    }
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
        ast::ExprKind::Go { .. }
        | ast::ExprKind::Select { .. }
        | ast::ExprKind::Closure { .. }
        | ast::ExprKind::MetaEval(_)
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
    prev: Option<&ModuleObservedRecord>,
) -> ModuleObservedRecord {
    // Fast path: unmodified file reuses cached AST prints, span tables, and dep sets!
    if let Some(p) = prev
        && p.file_id == file_id
        && p.text_fp == text_fp
    {
        let mut cloned = p.clone();
        cloned.coherence_fp = coherence_fp;
        return cloned;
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
            ast::ItemKind::Impl(_) => {
                // `impl` blocks are tracked via fine-grained `CoherenceIndex` (`coherence_fp`).
            }
            ast::ItemKind::Meta(
                ast::MetaItem::Spec { .. } | ast::MetaItem::Proof { .. } | ast::MetaItem::Formal(_),
            ) => {
                // Erased formal items never alter runtime lowering.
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
                let printed = zil_syntax::print::print_item(item);
                hash_bytes(&mut non_fn_h, &printed);
            }
        }
    }

    let mut top_fns = BTreeMap::new();
    for (item, f) in top_fn_items {
        let is_gci = fn_is_generic_or_ct_or_inline(f, &item.attributes);
        let runtime_ast_fp = compute_fn_runtime_ast_fp(item.public, &item.attributes, f);
        let deps = extract_fn_observed_deps(f, &import_targets);
        let spans = zil_syntax::print::collect_fn_spans(f);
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

    ModuleObservedRecord {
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
    }
}

fn compute_transitive_non_fn_fps(
    modules: &BTreeMap<String, ModuleObservedRecord>,
) -> BTreeMap<String, Fingerprint> {
    let mut out = BTreeMap::new();
    for path in modules.keys() {
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = vec![path.as_str()];
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(rec) = modules.get(cur) {
                for target in rec.import_targets.values() {
                    if modules.contains_key(target) && !visited.contains(target.as_str()) {
                        stack.push(target.as_str());
                    }
                }
            }
        }
        let mut h = FingerprintBuilder::new();
        h.update(b"ZIL-TRANS-NONFN-V1\0");
        h.update(&(visited.len() as u64).to_le_bytes());
        for p in visited {
            if let Some(rec) = modules.get(p) {
                hash_bytes(&mut h, p);
                h.update(&rec.non_fn_items_fp.0);
                h.update(&[u8::from(rec.has_comptime)]);
            }
        }
        out.insert(path.clone(), h.digest());
    }
    out
}

/// Builds the current compilation's structural observed snapshot.
pub(crate) fn build_current_observed_program(
    modules: &[ModuleInput<'_>],
    items: &Items<'_>,
    ctx: &ObservedContext<'_>,
) -> CurrentObservedProgram {
    let mut mod_recs = BTreeMap::new();
    for (i, m) in modules.iter().enumerate() {
        let file_id = ctx.file_ids.get(i).copied().unwrap_or(i as u32);
        let text_fp = ctx.text_fps.get(i).copied().unwrap_or(Fingerprint::ZERO);
        let coherence_fp = ctx
            .coherence_fps
            .get(i)
            .copied()
            .unwrap_or(Fingerprint::ZERO);
        let prev_mod = ctx.prev.and_then(|p| p.modules.get(&m.path));
        let rec = build_module_observed_record(m, file_id, text_fp, coherence_fp, prev_mod);
        mod_recs.insert(m.path.clone(), rec);
    }
    let module_transitive_non_fn_fps = compute_transitive_non_fn_fps(&mod_recs);

    let mut fn_meta = Vec::with_capacity(items.fns.len());
    for fdecl in &items.fns {
        let mod_idx = fdecl.module.0 as usize;
        let mod_path = modules
            .get(mod_idx)
            .map(|m| m.path.clone())
            .unwrap_or_default();
        let bare_name = fdecl.ast.name.clone();
        let is_top_level = fdecl.role == FnRoleSpec::Normal
            && fdecl.self_ty.is_none()
            && mod_recs
                .get(&mod_path)
                .and_then(|mr| mr.top_fns.get(&bare_name))
                .is_some_and(|tf| tf.spans.first().copied() == Some(fdecl.ast.span));

        if is_top_level
            && let Some(tf) = mod_recs
                .get(&mod_path)
                .and_then(|mr| mr.top_fns.get(&bare_name))
        {
            fn_meta.push(CurrentFnMeta {
                module_path: mod_path,
                bare_name,
                public: tf.public,
                is_top_level: true,
                is_generic_or_ct_or_inline: tf.is_generic_or_ct_or_inline,
                runtime_ast_fp: tf.runtime_ast_fp,
                deps: tf.deps.clone(),
                spans: tf.spans.clone(),
            });
        } else {
            let prev_fn = ctx.prev.and_then(|p| p.fns.get(&fdecl.name));
            let same_file = ctx
                .prev
                .and_then(|p| p.modules.get(&mod_path))
                .zip(mod_recs.get(&mod_path))
                .is_some_and(|(pm, cm)| pm.file_id == cm.file_id && pm.text_fp == cm.text_fp);
            if same_file && let Some(pf) = prev_fn {
                fn_meta.push(CurrentFnMeta {
                    module_path: mod_path,
                    bare_name,
                    public: pf.public,
                    is_top_level: false,
                    is_generic_or_ct_or_inline: pf.is_generic_or_ct_or_inline,
                    runtime_ast_fp: pf.runtime_ast_fp,
                    deps: pf.deps.clone(),
                    spans: pf.spans.clone(),
                });
            } else {
                let import_targets = mod_recs
                    .get(&mod_path)
                    .map(|mr| &mr.import_targets)
                    .cloned()
                    .unwrap_or_default();
                let is_gci =
                    !fdecl.generics.is_empty() || fn_is_generic_or_ct_or_inline(fdecl.ast, &[]);
                let runtime_ast_fp = compute_fn_runtime_ast_fp(false, &[], fdecl.ast);
                let deps = extract_fn_observed_deps(fdecl.ast, &import_targets);
                let spans = zil_syntax::print::collect_fn_spans(fdecl.ast);
                fn_meta.push(CurrentFnMeta {
                    module_path: mod_path,
                    bare_name,
                    public: false,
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
        module_transitive_non_fn_fps,
        fn_meta,
    }
}

/// Plans per-function reuse status and reverse dependency edges for Wave 0.
pub(crate) fn plan_observed_reuse(
    items: &Items<'_>,
    is_ct_flags: &[bool],
    reusable_modules: &HashSet<usize>,
    curr: &CurrentObservedProgram,
    prev: &ObservedBaseline,
) -> ObservedPlan {
    let n = items.fns.len();
    let mut status = vec![FnReuseStatus::Dirty; n];
    let mut tentative_consumers: Vec<Vec<usize>> = vec![Vec::new(); n];

    // Map `(module_path, bare_name) -> fidx` for top-level non-generic root functions.
    let mut curr_top_fn_index: HashMap<(&str, &str), usize> = HashMap::with_capacity(n);
    for (i, fdecl) in items.fns.iter().enumerate() {
        let meta = &curr.fn_meta[i];
        if meta.is_top_level && fdecl.generics.is_empty() && !is_ct_flags[i] {
            curr_top_fn_index.insert((meta.module_path.as_str(), meta.bare_name.as_str()), i);
        }
    }

    // Track per-module added/removed top-level fn names for shadowing detection.
    let mut mod_fn_sym_diff: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for (mpath, cm) in &curr.modules {
        let mut diff = BTreeSet::new();
        if let Some(pm) = prev.modules.get(mpath) {
            for name in cm.local_fn_names.symmetric_difference(&pm.local_fn_names) {
                diff.insert(name.as_str());
            }
        }
        mod_fn_sym_diff.insert(mpath.as_str(), diff);
    }

    // Pending dependency edges `(consumer_fidx -> vec![producer_fidx])` for tentative nodes.
    let mut pending_edges: Vec<(usize, Vec<usize>)> = Vec::new();

    for (i, fdecl) in items.fns.iter().enumerate() {
        if !fdecl.generics.is_empty() || is_ct_flags[i] {
            continue;
        }
        let mod_idx = fdecl.module.0 as usize;
        // Fast path: untouched module with unchanged transitive dep_iface_fp!
        if reusable_modules.contains(&mod_idx) {
            status[i] = FnReuseStatus::ReuseImmediate(None);
            continue;
        }

        let meta = &curr.fn_meta[i];
        let Some(curr_mod) = curr.modules.get(&meta.module_path) else {
            continue;
        };
        let Some(prev_mod) = prev.modules.get(&meta.module_path) else {
            continue;
        };
        let Some(prev_fn) = prev.fns.get(&fdecl.name) else {
            continue;
        };

        // Module-level prerequisites: no comptime, no duplicate fn names, unchanged
        // imports, unchanged non-fn items (transitive), unchanged coherence buckets.
        if curr_mod.has_comptime
            || prev_mod.has_comptime
            || curr_mod.has_duplicate_fn_names
            || prev_mod.has_duplicate_fn_names
            || curr_mod.file_id != prev_mod.file_id
            || curr_mod.imports_fp != prev_mod.imports_fp
            || curr_mod.non_fn_items_fp != prev_mod.non_fn_items_fp
            || curr_mod.coherence_fp != prev_mod.coherence_fp
            || curr.module_transitive_non_fn_fps.get(&meta.module_path)
                != prev.module_transitive_non_fn_fps.get(&meta.module_path)
        {
            continue;
        }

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
        if let Some(diff) = mod_fn_sym_diff.get(meta.module_path.as_str())
            && meta
                .deps
                .unqualified_idents
                .iter()
                .any(|id| diff.contains(id.as_str()))
        {
            continue;
        }

        // Span remap: `None` when file text is unchanged; fail-closed 1-to-1 bijection
        // when this function's own file was edited (comment / formal / unrelated sibling).
        let span_remap = if curr_mod.text_fp == prev_mod.text_fp {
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
            if cm.has_comptime
                || pm.has_comptime
                || cm.has_duplicate_fn_names
                || pm.has_duplicate_fn_names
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
                if cfn.runtime_ast_fp != pfn.runtime_ast_fp {
                    must_be_dirty = true;
                    break;
                }
                continue;
            }
            if let Some(&prod_idx) = curr_top_fn_index.get(&(tgt_mod.as_str(), sym.as_str())) {
                if cfn.runtime_ast_fp != pfn.runtime_ast_fp {
                    watched_producers.push(prod_idx);
                } else {
                    // Producer's own AST didn't change, but it might itself be TentativeReuse
                    // (e.g., transitive helper chain). Watch it!
                    watched_producers.push(prod_idx);
                }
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
                if cfn.runtime_ast_fp != pfn.runtime_ast_fp {
                    must_be_dirty = true;
                    break;
                }
                continue;
            }
            if let Some(&prod_idx) =
                curr_top_fn_index.get(&(meta.module_path.as_str(), ident.as_str()))
                && prod_idx != i
            {
                watched_producers.push(prod_idx);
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
    // `ReuseImmediate` (transitively) can be promoted to `ReuseImmediate` right now!
    // Also detect any tentative node reachable FROM a `Dirty` node (mutual recursion
    // SCC) and mark it `Dirty` up front so Wave 0 never has dirty -> tentative calls.
    let mut prod_of: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (cons, prods) in pending_edges {
        prod_of[cons] = prods;
    }

    // Fixed-point promotion of tentative nodes whose dependencies are all ReuseImmediate.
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

    // Build reverse edges for remaining `TentativeReuse` nodes, and detect cycles
    // between `Dirty` and `TentativeReuse` (any tentative node directly or transitively
    // called by a `Dirty` node is marked `Dirty` so mutual recursion runs in one SCC wave).
    let mut dirty_callees: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, meta) in curr.fn_meta.iter().enumerate() {
        if matches!(status[i], FnReuseStatus::Dirty) {
            for (tgt_mod, sym) in &meta.deps.qualified_reads {
                if let Some(&p) = curr_top_fn_index.get(&(tgt_mod.as_str(), sym.as_str()))
                    && p != i
                {
                    dirty_callees[i].push(p);
                }
            }
            for ident in &meta.deps.unqualified_idents {
                if let Some(&p) =
                    curr_top_fn_index.get(&(meta.module_path.as_str(), ident.as_str()))
                    && p != i
                {
                    dirty_callees[i].push(p);
                }
            }
        }
    }
    let mut stack: Vec<usize> = (0..n)
        .filter(|&i| matches!(status[i], FnReuseStatus::Dirty))
        .collect();
    while let Some(u) = stack.pop() {
        let callees: Vec<usize> = if !dirty_callees[u].is_empty() {
            dirty_callees[u].clone()
        } else {
            prod_of[u].clone()
        };
        for v in callees {
            if matches!(status[v], FnReuseStatus::TentativeReuse(_)) {
                status[v] = FnReuseStatus::Dirty;
                stack.push(v);
            }
        }
    }

    // Populate `tentative_consumers` for all surviving `TentativeReuse` functions.
    for (cons, prods) in prod_of.into_iter().enumerate() {
        if matches!(status[cons], FnReuseStatus::TentativeReuse(_)) {
            for p in prods {
                if !matches!(status[p], FnReuseStatus::ReuseImmediate(_)) {
                    tentative_consumers[p].push(cons);
                }
            }
        }
    }
    for list in &mut tentative_consumers {
        list.sort_unstable();
        list.dedup();
    }

    ObservedPlan {
        status,
        tentative_consumers,
    }
}

// ---------------------------------------------------------------------------
// Canonical Signature & Semantic Effect Fingerprinting (Early-Cutoff Oracle)
// ---------------------------------------------------------------------------

fn hash_ir_ty(h: &mut FingerprintBuilder, tys: &TyTable, ty: TyId, visiting_adts: &mut Vec<AdtId>) {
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
                            hash_ir_ty(h, tys, f.ty, visiting_adts);
                        }
                    }
                    visiting_adts.pop();
                }
            }
            if let Some(ga) = tys.get_args(*args) {
                h.update(&(ga.tys.len() as u64).to_le_bytes());
                for &t in &ga.tys {
                    hash_ir_ty(h, tys, t, visiting_adts);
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
                hash_ir_ty(h, tys, t, visiting_adts);
            }
        }
        TyKind::Array { element, length } => {
            h.update(b"ARR");
            h.update(&(*length as u64).to_le_bytes());
            hash_ir_ty(h, tys, *element, visiting_adts);
        }
        TyKind::Slice(elem) => {
            h.update(b"SLC");
            hash_ir_ty(h, tys, *elem, visiting_adts);
        }
        TyKind::Ref {
            region,
            mutability,
            pointee,
        } => {
            h.update(b"REF");
            hash_bytes(h, &format!("{region:?}{mutability:?}"));
            hash_ir_ty(h, tys, *pointee, visiting_adts);
        }
        TyKind::RawPtr { write, pointee } => {
            h.update(b"RAW");
            h.update(&[u8::from(*write)]);
            hash_ir_ty(h, tys, *pointee, visiting_adts);
        }
        TyKind::ScopePtr {
            region,
            addr,
            pointee,
        } => {
            h.update(b"SCP");
            hash_bytes(h, &format!("{region:?}{addr:?}"));
            hash_ir_ty(h, tys, *pointee, visiting_adts);
        }
        TyKind::ErrorUnion { ok, err } => {
            h.update(b"ERR");
            hash_ir_ty(h, tys, *ok, visiting_adts);
            hash_ir_ty(h, tys, *err, visiting_adts);
        }
        TyKind::FnPtr { params, result } => {
            h.update(b"FNP");
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                hash_ir_ty(h, tys, p, visiting_adts);
            }
            hash_ir_ty(h, tys, *result, visiting_adts);
        }
        TyKind::Closure { def, .. } => {
            h.update(b"CL");
            h.update(&(def.0 as u64).to_le_bytes());
        }
        TyKind::Dyn { def, .. } => {
            h.update(b"DYN");
            if let Some(d) = tys.get_dyn(*def) {
                hash_bytes(h, &d.name);
            }
        }
        TyKind::BoxDyn { def, .. } => {
            h.update(b"BDYN");
            if let Some(d) = tys.get_dyn(*def) {
                hash_bytes(h, &d.name);
            }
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
                    hash_ir_ty(h, tys, *element, visiting_adts);
                }
                zil_ir::body::OpaqueTy::Vec { element } => {
                    h.update(b"VC");
                    hash_ir_ty(h, tys, *element, visiting_adts);
                }
                zil_ir::body::OpaqueTy::VecIntoIter { element } => {
                    h.update(b"VI");
                    hash_ir_ty(h, tys, *element, visiting_adts);
                }
                zil_ir::body::OpaqueTy::Cell { inner } => {
                    h.update(b"CL");
                    hash_ir_ty(h, tys, *inner, visiting_adts);
                }
                zil_ir::body::OpaqueTy::Mutex { payload } => {
                    h.update(b"MX");
                    hash_ir_ty(h, tys, *payload, visiting_adts);
                }
                zil_ir::body::OpaqueTy::MutexGuard { region, payload } => {
                    h.update(b"MG");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *payload, visiting_adts);
                }
                zil_ir::body::OpaqueTy::ForeignCallback { params, result } => {
                    h.update(b"FC");
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        hash_ir_ty(h, tys, p, visiting_adts);
                    }
                    hash_ir_ty(h, tys, *result, visiting_adts);
                }
                zil_ir::body::OpaqueTy::AsyncTask { region, result } => {
                    h.update(b"AT");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *result, visiting_adts);
                }
                zil_ir::body::OpaqueTy::AsyncTaskReservation { region, result } => {
                    h.update(b"AR");
                    hash_bytes(h, &format!("{region:?}"));
                    hash_ir_ty(h, tys, *result, visiting_adts);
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

/// Computes the canonical semantic **Signature** fingerprint of a root function.
pub(crate) fn compute_fn_sig_fp(
    fdecl: &FnDecl<'_>,
    meta: &CurrentFnMeta,
    sig: &FnSig,
    tys: &TyTable,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-FN-SIG-V1\0");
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
    h.update(&(fdecl.params.len() as u64).to_le_bytes());
    for p in &fdecl.params {
        h.update(&[u8::from(p.mutable)]);
        hash_bytes(&mut h, &p.name);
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
    let mut visiting = Vec::new();
    h.update(&(sig.params.len() as u64).to_le_bytes());
    for &p in &sig.params {
        hash_ir_ty(&mut h, tys, p, &mut visiting);
    }
    hash_ir_ty(&mut h, tys, sig.result, &mut visiting);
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
        Operand::Copy(p) | Operand::Move(p) => match p.root {
            PlaceRoot::Local(l) => body.locals.get(l.index()).map(|d| d.ty),
            PlaceRoot::Capture(_) => None,
        },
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

/// Computes interprocedural [`BodyEffectSummary`] for `target_fn_ids` in `module`,
/// seeding any already-known summaries (e.g. from `ObservedBaseline` for reused callees).
pub(crate) fn compute_body_effect_summaries(
    module: &Module,
    target_fn_ids: &[FnId],
    seeded: &HashMap<FnId, BodyEffectSummary>,
) -> HashMap<FnId, BodyEffectSummary> {
    let mut summaries: HashMap<FnId, BodyEffectSummary> = seeded.clone();
    for &fid in target_fn_ids {
        summaries.entry(fid).or_default();
    }

    // Iterate monotone fixpoint over target_fn_ids (bounded by lattice height).
    for _iter in 0..64 {
        let mut changed = false;
        for &fid in target_fn_ids {
            let Some(func) = module.functions.get(fid.index()) else {
                continue;
            };
            let body = &func.body;
            if body.blocks.is_empty() {
                continue;
            }
            let next = analyze_single_body_effects(module, body, &summaries);
            if summaries.get(&fid) != Some(&next) {
                summaries.insert(fid, next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    summaries
}

fn analyze_single_body_effects(
    module: &Module,
    body: &Body,
    known: &HashMap<FnId, BodyEffectSummary>,
) -> BodyEffectSummary {
    let mut out = BodyEffectSummary {
        may_suspend_ir: body_contains_suspend(body),
        has_unmodeled_effect: body.param_count >= 64
            || body.closure.is_some()
            || !body.captures.is_empty(),
        ..BodyEffectSummary::default()
    };

    let param0_is_adt_ref = body
        .locals
        .first()
        .and_then(|d| module.tys.get(d.ty))
        .is_some_and(|k| {
            matches!(k, TyKind::Ref { pointee, .. } if matches!(module.tys.get(*pointee), Some(TyKind::Adt { .. })))
        });
    let mut recv_fields: Option<BTreeSet<(u32, bool)>> = param0_is_adt_ref.then(BTreeSet::new);

    let mut deps: Vec<u64> = vec![0; body.locals.len()];
    for (p, slot) in deps
        .iter_mut()
        .enumerate()
        .take((body.param_count as usize).min(64))
    {
        *slot = 1u64 << p;
    }

    let record_recv_access = |p: &Place, write: bool, rf: &mut Option<BTreeSet<(u32, bool)>>| {
        let Some(set) = rf else {
            return;
        };
        if p.root != PlaceRoot::Local(zil_ir::body::Local(0)) {
            return;
        }
        match p.projections.as_slice() {
            [] => {}
            [Projection::Deref, Projection::Field(fr), ..] => {
                set.insert((fr.field.0, write));
            }
            _ => {
                *rf = None;
            }
        }
    };

    // Local flow fixpoint within the function body.
    for _ in 0..32 {
        let mut local_changed = false;
        for blk in &body.blocks {
            for inst in &blk.instructions {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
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
                            Rvalue::Ref {
                                place, mutability, ..
                            } => {
                                record_recv_access(
                                    place,
                                    *mutability == zil_ir::body::Mutability::Exclusive,
                                    &mut recv_fields,
                                );
                                place_root_param_mask(place, &deps)
                            }
                            Rvalue::Reserve { place, .. } => {
                                record_recv_access(place, true, &mut recv_fields);
                                place_root_param_mask(place, &deps)
                            }
                            Rvalue::AddrOf { place, write } => {
                                record_recv_access(place, *write, &mut recv_fields);
                                place_root_param_mask(place, &deps)
                            }
                            Rvalue::SliceRef {
                                place, mutability, ..
                            } => {
                                record_recv_access(
                                    place,
                                    *mutability == zil_ir::body::Mutability::Exclusive,
                                    &mut recv_fields,
                                );
                                place_root_param_mask(place, &deps)
                            }
                            Rvalue::Discriminant(p) | Rvalue::ErrorArm(p) | Rvalue::Len(p) => {
                                record_recv_access(p, false, &mut recv_fields);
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
                        record_recv_access(dest, true, &mut recv_fields);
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
                        }
                        if let PlaceRoot::Local(l) = dest.root
                            && l.index() < deps.len()
                        {
                            let merged = deps[l.index()] | rhs_mask;
                            if merged != deps[l.index()] {
                                deps[l.index()] = merged;
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::Replace { place, value, old } => {
                        record_recv_access(place, true, &mut recv_fields);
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
                        }
                        if let PlaceRoot::Local(l) = place.root
                            && l.index() < deps.len()
                        {
                            let merged = deps[l.index()] | vmask;
                            if merged != deps[l.index()] {
                                deps[l.index()] = merged;
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::Swap { left, right } => {
                        record_recv_access(left, true, &mut recv_fields);
                        record_recv_access(right, true, &mut recv_fields);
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
                        }
                        if let PlaceRoot::Local(r) = right.root
                            && r.index() < deps.len()
                        {
                            let merged = deps[r.index()] | lm;
                            if merged != deps[r.index()] {
                                deps[r.index()] = merged;
                                local_changed = true;
                            }
                        }
                    }
                    InstructionKind::SerialEnter { .. } => {
                        out.enters_serial_ir = true;
                    }
                    InstructionKind::RegisterDefer { .. } => {
                        out.has_unmodeled_effect = true;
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
                    | InstructionKind::SerialExit { .. } => {}
                }
            }
            match &blk.terminator {
                Terminator::Return { value } => {
                    out.return_param_mask |= operand_param_mask(value, &deps);
                }
                Terminator::Call {
                    callee, args, dest, ..
                } => {
                    let arg_masks: Vec<u64> =
                        args.iter().map(|a| operand_param_mask(a, &deps)).collect();
                    let ret_mask = match callee {
                        Callee::Direct(cid) => {
                            if let Some(csum) = known.get(cid) {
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
                                if let Some(first_arg) = args.first()
                                    && matches!(
                                        first_arg,
                                        Operand::Copy(p) | Operand::Move(p)
                                            if p.root == PlaceRoot::Local(zil_ir::body::Local(0))
                                                && p.projections.is_empty()
                                    )
                                {
                                    match (&mut recv_fields, &csum.receiver_fields) {
                                        (Some(set), Some(cfields)) => {
                                            for &cf in cfields {
                                                set.insert(cf);
                                            }
                                        }
                                        (Some(_), None) => {
                                            recv_fields = None;
                                        }
                                        (None, _) => {}
                                    }
                                }
                                rm
                            } else {
                                out.has_unmodeled_effect = true;
                                recv_fields = None;
                                arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                            }
                        }
                        Callee::Intrinsic(op) => {
                            if matches!(op, IntrinsicOp::SerialExecNew) {
                                out.enters_serial_ir = true;
                            }
                            if intrinsic_mutates_arg0(*op)
                                && let Some(&a0) = arg_masks.first()
                            {
                                out.mutating_params |= a0;
                            }
                            arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                        }
                        Callee::Indirect(_)
                        | Callee::Closure { .. }
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_) => {
                            out.has_unmodeled_effect = true;
                            recv_fields = None;
                            for &am in &arg_masks {
                                out.mutating_params |= am;
                                out.addr_store_params |= am;
                            }
                            arg_masks.iter().copied().fold(0u64, |acc, m| acc | m)
                        }
                    };
                    if let PlaceRoot::Local(l) = dest.root
                        && l.index() < deps.len()
                    {
                        let merged = deps[l.index()] | ret_mask;
                        if merged != deps[l.index()] {
                            deps[l.index()] = merged;
                            local_changed = true;
                        }
                    }
                }
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Assert { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_) => {}
            }
        }
        if !local_changed {
            break;
        }
    }

    out.receiver_fields = recv_fields.map(|set| set.into_iter().collect());
    out
}

/// Computes the canonical semantic **Effects** fingerprint of a function.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_fn_effect_fp(
    fdecl: &FnDecl<'_>,
    meta: &CurrentFnMeta,
    types: &Types,
    susp: &ModuleSuspendSummary,
    fn_may_suspend: bool,
    domain_deps: &[EffectiveDomainBorrowDep],
    body_effects: &BodyEffectSummary,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-FN-EFFECT-V1\0");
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
    // Pure Body-IR interprocedural effects (return provenance, mutation, addr store, receiver fields).
    h.update(&body_effects.return_param_mask.to_le_bytes());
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
    // Fail-closed: if generic, inline, CT, opaque return, or unmodeled, fold exact AST fp
    // into `effect_fp` so downstream consumers NEVER cut off on unmodeled semantics.
    let has_opaque_ret = matches!(
        types.data(types.shallow(fdecl.result)),
        TyData::OpaqueReturn { .. } | TyData::ImplCallable { .. }
    );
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
