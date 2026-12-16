//! Module export-signature dependency fingerprinting and incremental Body IR reuse.
//!
//! ## Soundness & Invariants
//! 1. `export_sig_fp(M)` hashes every externally visible declaration of `M`
//!    without depending on byte offsets (`Span`s), so adding/removing lines inside
//!    a private function or non-generic `pub fn` body does NOT perturb `export_sig_fp(M)`.
//! 2. `global_coherence_fp` hashes all `trait`, `impl`, and `extern` declarations
//!    across the entire program so cross-module method/trait resolution changes
//!    always invalidate conservatively.
//! 3. `dep_iface_fp(M)` hashes `(global_coherence_fp, transitive_imports(M) -> export_sig_fp)`.
//!    If `M` contains compile-time `#(...)` expressions or `Meta` items, `M` is
//!    marked `has_comptime = true` and always freshly typechecked/evaluated.
//! 4. A reused function's Body IR & `FunctionSourceMap` are remapped into the
//!    current `Module` transactionally (verifying exact structural match of every
//!    referenced `AdtDef`, `ForeignDecl`, and callee `FnSig`). Any mismatch rolls
//!    back cleanly and falls through to fresh `infer_fn` + `Mono::lower_fn`.
//! 5. Fresh `verify_ct_original_definitions`, `check_fidelity`, and `check_module`
//!    (`verification_runs == 1`) ALWAYS execute on the assembled module in `zil-driver`.

use crate::ModuleInput;
use crate::build::Mono;
use crate::items::FnRoleSpec;
use crate::thir::FnRef;
use std::collections::{HashMap, HashSet};
use zil_base::{Fingerprint, FingerprintBuilder, Span};
use zil_ir::body::{
    AdtDef, AdtId, AggregateKind, ArgsId, Block, BlockInvariant, Body, Callee, Certificate,
    DropFlag, FieldRef, FlagClaim, FnId, FnRole, FnSig, ForeignId, Function, FunctionCertificate,
    FunctionSourceMap, GenericArgs, Instruction, InstructionKind, LocalDecl, Module, OpLocation,
    Operand, Place, PlaceInit, Projection, Rvalue, SourceMap, SourceRelation, StaticId, TagClaim,
    Terminator, TyId, TyKind, VariantClaim,
};
use zil_syntax::ast;

/// Per-module structural fingerprint record stored in incremental baselines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleDepRecord {
    pub logical_path: String,
    pub file_id: u32,
    pub text_fp: Fingerprint,
    pub export_sig_fp: Fingerprint,
    pub dep_iface_fp: Fingerprint,
    pub has_comptime: bool,
}

/// Incremental baseline supplied to [`crate::lower_program_incremental`].
pub struct IncrementalBaseline<'b> {
    pub prev_module: &'b Module,
    pub prev_source_map: &'b SourceMap,
    pub prev_cert: Option<&'b Certificate>,
    pub reusable_modules: &'b HashSet<usize>,
}

/// Computes per-module export-signature and transitive dependency fingerprints
/// in strictly linear `O(V + E)` time via iterative Tarjan SCC condensation.
///
/// `source_texts[i]` is the raw UTF-8 text for `modules[i]` (used to slice exact
/// span-offset-invariant bytes for exported generic/CT/const expressions).
/// `import_edges[i]` lists the indices of modules directly imported by `modules[i]`.
pub fn compute_module_dep_records(
    modules: &[ModuleInput<'_>],
    file_ids: &[u32],
    text_fps: &[Fingerprint],
    source_texts: &[&str],
    import_edges: &[Vec<usize>],
) -> Vec<ModuleDepRecord> {
    let n = modules.len();
    let mut suspend_summaries = Vec::with_capacity(n);
    let mut export_fps = Vec::with_capacity(n);
    let mut has_comptimes = Vec::with_capacity(n);

    for (i, m) in modules.iter().enumerate() {
        let src = source_texts.get(i).copied().unwrap_or("");
        let susp = compute_module_suspend_summary(m.ast, src);
        export_fps.push(module_export_signature_fp_with_suspend(
            &m.path, m.ast, src, &susp,
        ));
        suspend_summaries.push(susp);
        has_comptimes.push(module_has_comptime(m.ast));
    }

    let global_coherence = global_coherence_fp(modules, source_texts, &suspend_summaries);

    // 1. Iterative Tarjan's SCC algorithm: stack-safe on 10k+ deep chains, O(V + E).
    //    Tarjan emits SCCs in reverse topological order (sink SCCs first).
    struct TarjanFrame {
        v: usize,
        edge_idx: usize,
    }
    let mut index_counter = 0usize;
    let mut indices = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack = Vec::with_capacity(n);
    let mut call_stack: Vec<TarjanFrame> = Vec::new();
    let mut sccs: Vec<Vec<usize>> = Vec::new();
    let mut scc_of = vec![0usize; n];

    for start in 0..n {
        if indices[start] != usize::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push(TarjanFrame {
            v: start,
            edge_idx: 0,
        });

        while let Some(frame) = call_stack.last_mut() {
            let v = frame.v;
            let edges = import_edges.get(v).map(Vec::as_slice).unwrap_or(&[]);
            if frame.edge_idx < edges.len() {
                let w = edges[frame.edge_idx];
                frame.edge_idx += 1;
                if w >= n {
                    continue;
                }
                if indices[w] == usize::MAX {
                    indices[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    call_stack.push(TarjanFrame { v: w, edge_idx: 0 });
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                call_stack.pop();
                if let Some(parent) = call_stack.last() {
                    lowlink[parent.v] = lowlink[parent.v].min(lowlink[v]);
                }
                if lowlink[v] == indices[v] {
                    let scc_id = sccs.len();
                    let mut members = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc_of[w] = scc_id;
                        members.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(members);
                }
            }
        }
    }

    // 2. Bottom-up condensed DAG memoization: every outgoing child SCC has a
    //    strictly smaller SCC id and is already hashed.
    let num_sccs = sccs.len();
    let mut scc_min_path: Vec<&str> = vec![""; num_sccs];
    let mut scc_export_fp: Vec<Fingerprint> = vec![Fingerprint::ZERO; num_sccs];
    let mut scc_text_fp: Vec<Fingerprint> = vec![Fingerprint::ZERO; num_sccs];
    let mut child_sccs: Vec<usize> = Vec::new();

    for scc_id in 0..num_sccs {
        sccs[scc_id].sort_by(|&a, &b| modules[a].path.cmp(&modules[b].path));
        if let Some(&first) = sccs[scc_id].first() {
            scc_min_path[scc_id] = modules[first].path.as_str();
        }

        child_sccs.clear();
        for &u in &sccs[scc_id] {
            if let Some(edges) = import_edges.get(u) {
                for &v in edges {
                    if v < n {
                        let child = scc_of[v];
                        if child != scc_id {
                            child_sccs.push(child);
                        }
                    }
                }
            }
        }
        child_sccs.sort_by(|&a, &b| scc_min_path[a].cmp(scc_min_path[b]));
        child_sccs.dedup();

        let mut he = FingerprintBuilder::new();
        he.update(b"zil-scc-export-v2\0");
        he.update(&(sccs[scc_id].len() as u64).to_le_bytes());
        for &u in &sccs[scc_id] {
            hash_str(&mut he, &modules[u].path);
            he.update(&export_fps[u].0);
        }
        he.update(&(child_sccs.len() as u64).to_le_bytes());
        for &c in &child_sccs {
            he.update(&scc_export_fp[c].0);
        }
        scc_export_fp[scc_id] = he.digest();

        let mut ht = FingerprintBuilder::new();
        ht.update(b"zil-scc-text-v2\0");
        ht.update(&(sccs[scc_id].len() as u64).to_le_bytes());
        for &u in &sccs[scc_id] {
            hash_str(&mut ht, &modules[u].path);
            ht.update(&text_fps[u].0);
        }
        ht.update(&(child_sccs.len() as u64).to_le_bytes());
        for &c in &child_sccs {
            ht.update(&scc_text_fp[c].0);
        }
        scc_text_fp[scc_id] = ht.digest();
    }

    // 3. Per-module dep_iface_fp combines global coherence, sorted direct imports
    //    (each carrying its entire transitive SCC export digest), and if the module
    //    belongs to a cycle (SCC size > 1), its own SCC export digest.
    let mut records = Vec::with_capacity(n);
    let mut direct_imports: Vec<usize> = Vec::new();
    for i in 0..n {
        direct_imports.clear();
        if let Some(edges) = import_edges.get(i) {
            for &d in edges {
                if d < n && d != i {
                    direct_imports.push(d);
                }
            }
        }
        direct_imports.sort_by(|&a, &b| modules[a].path.cmp(&modules[b].path));
        direct_imports.dedup();

        let mut h = FingerprintBuilder::new();
        h.update(b"zil-mod-dep-v2\0");
        h.update(&global_coherence.0);
        let my_scc = scc_of[i];
        if sccs[my_scc].len() > 1 {
            h.update(b"CYC");
            h.update(&scc_export_fp[my_scc].0);
            if has_comptimes[i] {
                h.update(&scc_text_fp[my_scc].0);
            }
        } else {
            h.update(b"DAG");
        }
        h.update(&(direct_imports.len() as u64).to_le_bytes());
        for &d in &direct_imports {
            hash_str(&mut h, &modules[d].path);
            h.update(&export_fps[d].0);
            let dscc = scc_of[d];
            h.update(&scc_export_fp[dscc].0);
            if has_comptimes[i] {
                h.update(&text_fps[d].0);
                h.update(&scc_text_fp[dscc].0);
            }
        }

        records.push(ModuleDepRecord {
            logical_path: modules[i].path.clone(),
            file_id: file_ids.get(i).copied().unwrap_or(i as u32),
            text_fp: text_fps[i],
            export_sig_fp: export_fps[i],
            dep_iface_fp: h.digest(),
            has_comptime: has_comptimes[i],
        });
    }

    records
}

/// Returns the set of module indices whose source text, `FileId`, and transitive
/// imported export signatures are 100% unchanged relative to `prev`.
pub fn compute_reusable_modules(
    curr: &[ModuleDepRecord],
    prev: &[ModuleDepRecord],
) -> HashSet<usize> {
    let prev_by_path: HashMap<&str, &ModuleDepRecord> =
        prev.iter().map(|r| (r.logical_path.as_str(), r)).collect();
    let mut reusable = HashSet::new();
    for (i, c) in curr.iter().enumerate() {
        if c.has_comptime {
            continue;
        }
        if let Some(p) = prev_by_path.get(c.logical_path.as_str())
            && p.file_id == c.file_id
            && p.text_fp == c.text_fp
            && p.dep_iface_fp == c.dep_iface_fp
            && !p.has_comptime
        {
            reusable.insert(i);
        }
    }
    reusable
}

// ---------------------------------------------------------------------------
// Span-independent export-signature hashing
// ---------------------------------------------------------------------------

fn hash_str(h: &mut FingerprintBuilder, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn hash_path(h: &mut FingerprintBuilder, p: &[String]) {
    h.update(&(p.len() as u64).to_le_bytes());
    for seg in p {
        hash_str(h, seg);
    }
}

fn hash_span_slice(h: &mut FingerprintBuilder, src: &str, span: Span) {
    let start = span.start;
    let end = span.end;
    if let Some(slice) = src.get(start..end) {
        h.update(b"S");
        hash_str(h, slice);
    } else {
        h.update(b"X");
        h.update(&span.start.to_le_bytes());
        h.update(&span.end.to_le_bytes());
    }
}

fn type_ref_mentions_ct_type(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            (path.len() == 1 && path[0] == "Type")
                || args.iter().any(|a| match a {
                    ast::GenericArg::Type(t) => type_ref_mentions_ct_type(t),
                    ast::GenericArg::Scope(_)
                    | ast::GenericArg::Const(_)
                    | ast::GenericArg::AssociatedBinding(_) => false,
                })
        }
        ast::TypeKind::Ref { ty: inner, .. }
        | ast::TypeKind::ScopePtr { ty: inner, .. }
        | ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Array { element: inner, .. }
        | ast::TypeKind::Optional { ty: inner }
        | ast::TypeKind::ForScope { ty: inner, .. } => type_ref_mentions_ct_type(inner),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::Impl(ts) => {
            ts.iter().any(type_ref_mentions_ct_type)
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. } => {
            params.iter().any(type_ref_mentions_ct_type) || type_ref_mentions_ct_type(result)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_mentions_ct_type(ok) || type_ref_mentions_ct_type(err)
        }
        ast::TypeKind::Dyn { .. } => false,
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
            true
        }
    }
}

fn fn_is_ct_type_ast(f: &ast::Function) -> bool {
    f.return_type
        .as_ref()
        .is_some_and(type_ref_mentions_ct_type)
        || f.params.iter().any(|p| type_ref_mentions_ct_type(&p.ty))
}

fn hash_attrs(h: &mut FingerprintBuilder, attrs: &[ast::Attribute], src: &str) {
    h.update(&(attrs.len() as u64).to_le_bytes());
    for a in attrs {
        hash_path(h, &a.path);
        if let Some(sv) = &a.string_value {
            h.update(b"1");
            hash_str(h, sv);
        } else {
            h.update(b"0");
        }
        h.update(&(a.arguments.len() as u64).to_le_bytes());
        for arg in &a.arguments {
            hash_span_slice(h, src, arg.span);
        }
    }
}

fn hash_scope_ref(h: &mut FingerprintBuilder, scope: &ast::ScopeRef) {
    hash_path(h, &scope.path);
}

fn hash_source_ref(h: &mut FingerprintBuilder, source: &ast::SourceRef) {
    match source {
        ast::SourceRef::Path(path) => {
            h.update(b"P");
            hash_path(h, path);
        }
        ast::SourceRef::Set(items) => {
            h.update(b"S");
            h.update(&(items.len() as u64).to_le_bytes());
            for item in items {
                hash_source_ref(h, item);
            }
        }
    }
}

fn hash_generic_arg(h: &mut FingerprintBuilder, arg: &ast::GenericArg, src: &str) {
    match arg {
        ast::GenericArg::Scope(s) => {
            h.update(b"L");
            hash_scope_ref(h, s);
        }
        ast::GenericArg::Type(t) => {
            h.update(b"T");
            hash_type_ref(h, t, src);
        }
        ast::GenericArg::Const(e) => {
            h.update(b"C");
            hash_span_slice(h, src, e.span);
        }
        ast::GenericArg::AssociatedBinding(b) => {
            h.update(b"B");
            hash_dyn_binding(h, b, src);
        }
    }
}

fn hash_dyn_binding(h: &mut FingerprintBuilder, b: &ast::DynBinding, src: &str) {
    match &b.kind {
        ast::DynBindingKind::Type { member, value } => {
            h.update(b"BT");
            hash_path(h, member);
            hash_type_ref(h, value, src);
        }
        ast::DynBindingKind::Constant { member, ty, value } => {
            h.update(b"BC");
            hash_path(h, member);
            hash_type_ref(h, ty, src);
            hash_span_slice(h, src, value.span);
        }
        ast::DynBindingKind::Method { member, arguments } => {
            h.update(b"BM");
            hash_path(h, member);
            h.update(&(arguments.len() as u64).to_le_bytes());
            for a in arguments {
                hash_generic_arg(h, a, src);
            }
        }
    }
}

fn hash_type_ref(h: &mut FingerprintBuilder, ty: &ast::TypeRef, src: &str) {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            h.update(b"TN");
            hash_path(h, path);
            h.update(&(args.len() as u64).to_le_bytes());
            for a in args {
                hash_generic_arg(h, a, src);
            }
        }
        ast::TypeKind::Ref {
            ty: inner,
            unique,
            source,
        } => {
            h.update(b"TR");
            h.update(&[u8::from(*unique)]);
            if let Some(src_ref) = source {
                h.update(b"1");
                hash_source_ref(h, src_ref);
            } else {
                h.update(b"0");
            }
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::ScopePtr { ty: inner, scope } => {
            h.update(b"TS");
            if let Some(scope_ref) = scope {
                h.update(b"1");
                hash_scope_ref(h, scope_ref);
            } else {
                h.update(b"0");
            }
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::RawPtr { ty: inner, write } => {
            h.update(b"TP");
            h.update(&[u8::from(*write)]);
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::Tuple(ts) => {
            h.update(b"TT");
            h.update(&(ts.len() as u64).to_le_bytes());
            for t in ts {
                hash_type_ref(h, t, src);
            }
        }
        ast::TypeKind::Group(inner) => {
            h.update(b"TG");
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::Relaxed(inner) => {
            h.update(b"TX");
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::Array { element, length } => {
            h.update(b"TA");
            hash_type_ref(h, element, src);
            if let Some(len) = length {
                h.update(b"1");
                hash_span_slice(h, src, len.span);
            } else {
                h.update(b"0");
            }
        }
        ast::TypeKind::Function {
            params,
            result,
            contract,
        } => {
            h.update(b"TF");
            h.update(&(params.len() as u64).to_le_bytes());
            for p in params {
                hash_type_ref(h, p, src);
            }
            hash_type_ref(h, result, src);
            if let Some(c) = contract {
                h.update(b"1");
                hash_span_slice(h, src, c.span);
            } else {
                h.update(b"0");
            }
        }
        ast::TypeKind::ForeignFunction {
            abi,
            params,
            result,
        } => {
            h.update(b"TX");
            hash_str(h, abi);
            h.update(&(params.len() as u64).to_le_bytes());
            for p in params {
                hash_type_ref(h, p, src);
            }
            hash_type_ref(h, result, src);
        }
        ast::TypeKind::Optional { ty: inner } => {
            h.update(b"TO");
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            h.update(b"TE");
            hash_type_ref(h, ok, src);
            hash_type_ref(h, err, src);
        }
        ast::TypeKind::Union(ts) => {
            h.update(b"TU");
            h.update(&(ts.len() as u64).to_le_bytes());
            for t in ts {
                hash_type_ref(h, t, src);
            }
        }
        ast::TypeKind::Dyn {
            path,
            args,
            bindings,
        } => {
            h.update(b"TD");
            hash_path(h, path);
            h.update(&(args.len() as u64).to_le_bytes());
            for a in args {
                hash_generic_arg(h, a, src);
            }
            h.update(&(bindings.len() as u64).to_le_bytes());
            for b in bindings {
                hash_dyn_binding(h, b, src);
            }
        }
        ast::TypeKind::ForScope { scope, ty: inner } => {
            h.update(b"TL");
            hash_str(h, scope);
            hash_type_ref(h, inner, src);
        }
        ast::TypeKind::Impl(ts) => {
            h.update(b"TI");
            h.update(&(ts.len() as u64).to_le_bytes());
            for t in ts {
                hash_type_ref(h, t, src);
            }
        }
        ast::TypeKind::MetaEval(e) => {
            h.update(b"TME");
            hash_span_slice(h, src, e.span);
        }
        ast::TypeKind::MetaSplice(e) => {
            h.update(b"TMS");
            hash_span_slice(h, src, e.span);
        }
        ast::TypeKind::MetaBlock(b) => {
            h.update(b"TMB");
            hash_span_slice(h, src, b.span);
        }
    }
}

fn hash_generic_params(h: &mut FingerprintBuilder, gs: &[ast::GenericParam], src: &str) {
    h.update(&(gs.len() as u64).to_le_bytes());
    for g in gs {
        hash_str(h, &g.name);
        match &g.kind {
            ast::GenericParamKind::Type(bounds) => {
                h.update(b"GT");
                h.update(&(bounds.len() as u64).to_le_bytes());
                for b in bounds {
                    hash_type_ref(h, b, src);
                }
            }
            ast::GenericParamKind::Scope => h.update(b"GL"),
            ast::GenericParamKind::Const(ty) => {
                h.update(b"GC");
                hash_type_ref(h, ty, src);
            }
        }
    }
}

fn hash_bound_clauses(h: &mut FingerprintBuilder, clauses: &[ast::BoundClause], src: &str) {
    h.update(&(clauses.len() as u64).to_le_bytes());
    for c in clauses {
        match &c.subject {
            ast::BoundSubject::Type(t) => {
                h.update(b"BT");
                hash_type_ref(h, t, src);
            }
            ast::BoundSubject::Scope(l) => {
                h.update(b"BL");
                hash_str(h, l);
            }
        }
        h.update(&(c.bounds.len() as u64).to_le_bytes());
        for b in &c.bounds {
            hash_type_ref(h, b, src);
        }
        if let Some(sb) = &c.scope_bound {
            h.update(b"1");
            hash_str(h, sb);
        } else {
            h.update(b"0");
        }
    }
}

/// Intra-module conservative transitive suspend reachability summary.
///
/// Keyed by AST function node pointer (`*const ast::Function as usize`) valid
/// for the lifetime of `&ast::Module`. If any function or private helper in the
/// module invokes `yield_now`/`blocking`/`suspend`, reachability is propagated backward
/// across all intra-module function/method identifier references to a fixpoint.
#[derive(Default)]
pub(crate) struct ModuleSuspendSummary {
    suspending_fns: HashSet<usize>,
}

impl ModuleSuspendSummary {
    pub(crate) fn may_suspend(&self, f: &ast::Function) -> bool {
        self.suspending_fns
            .contains(&(f as *const ast::Function as usize))
    }
}

fn fn_body_text<'a>(f: &ast::Function, src: &'a str) -> &'a str {
    match &f.body {
        ast::FunctionBody::Block(b) => src.get(b.span.start..b.span.end).unwrap_or(""),
        ast::FunctionBody::Expression(e) => src.get(e.span.start..e.span.end).unwrap_or(""),
        ast::FunctionBody::Declaration => "",
    }
}

fn collect_body_idents<'a>(body: &'a str, out: &mut HashSet<&'a str>) {
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.insert(&body[start..i]);
        } else {
            i += 1;
        }
    }
}

fn fn_directly_suspends(f: &ast::Function) -> bool {
    fn block_susp(b: &ast::Block) -> bool {
        b.statements.iter().any(stmt_susp)
    }
    fn cond_susp(c: &ast::Condition) -> bool {
        match c {
            ast::Condition::Expression(e) => expr_susp(e),
            ast::Condition::Let { value, .. } => expr_susp(value),
        }
    }
    fn arrow_susp(a: &ast::ArrowBody) -> bool {
        match a {
            ast::ArrowBody::Expression(e) => expr_susp(e),
            ast::ArrowBody::Block(b) => block_susp(b),
        }
    }
    fn stmt_susp(s: &ast::Stmt) -> bool {
        match &s.kind {
            ast::StmtKind::Binding { value, .. }
            | ast::StmtKind::Yield(value)
            | ast::StmtKind::Expression(value) => expr_susp(value),
            ast::StmtKind::Return(opt) => opt.as_ref().is_some_and(expr_susp),
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => false,
            ast::StmtKind::Defer(b)
            | ast::StmtKind::Unsafe(b)
            | ast::StmtKind::Loop { body: b, .. } => block_susp(b),
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                cond_susp(condition)
                    || block_susp(then_body)
                    || else_body.as_ref().is_some_and(|eb| match eb {
                        ast::ElseBranch::Block(b) => block_susp(b),
                        ast::ElseBranch::If(st) => stmt_susp(st),
                    })
            }
            ast::StmtKind::While {
                condition, body, ..
            } => cond_susp(condition) || block_susp(body),
            ast::StmtKind::For { iterable, body, .. } => expr_susp(iterable) || block_susp(body),
            ast::StmtKind::Match { value, arms } => {
                expr_susp(value)
                    || arms
                        .iter()
                        .any(|a| a.guard.as_ref().is_some_and(expr_susp) || arrow_susp(&a.body))
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::CoalesceAssign { target, value }
            | ast::StmtKind::XorAssign { target, value } => expr_susp(target) || expr_susp(value),
        }
    }
    fn expr_susp(e: &ast::Expr) -> bool {
        match &e.kind {
            // `select` and `go` (implicit task-scope wait at scope exit) suspend.
            ast::ExprKind::Select { .. } | ast::ExprKind::Go { .. } => true,
            // Closures do not suspend the enclosing function merely by being constructed.
            ast::ExprKind::Closure { .. } => false,
            ast::ExprKind::Call { callee, arguments } => {
                let direct_name = if let ast::ExprKind::Name(n) = &callee.kind {
                    Some(n.as_str())
                } else if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee.kind {
                    if let ast::ExprKind::Name(n) = &inner.kind {
                        Some(n.as_str())
                    } else if let ast::ExprKind::Member {
                        member: ast::MemberName::Name(n),
                        ..
                    } = &inner.kind
                    {
                        Some(n.as_str())
                    } else {
                        None
                    }
                } else if let ast::ExprKind::Member {
                    member: ast::MemberName::Name(n),
                    ..
                } = &callee.kind
                {
                    Some(n.as_str())
                } else {
                    None
                };
                if matches!(
                    direct_name,
                    Some(
                        "yield_now"
                            | "blocking"
                            | "suspend"
                            | "async_io_wait"
                            | "async_sleep_until"
                            | "async_wait_i32"
                            | "async_wait_i64"
                            | "async_wait_task_scope"
                            | "sleep_until_ns"
                            | "sleep_ns"
                            | "sleep_ms"
                            | "sleep"
                            | "sleep_until"
                            | "wait"
                            | "cancel"
                    )
                ) {
                    return true;
                }
                expr_susp(callee) || arguments.iter().any(|a| expr_susp(&a.value))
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
            | ast::ExprKind::TypeApply { callee: x, .. }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::MetaEval(x)
            | ast::ExprKind::MetaSplice(x) => expr_susp(x),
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
            } => expr_susp(left) || expr_susp(right),
            ast::ExprKind::Slice { object, start, end } => {
                expr_susp(object)
                    || start.as_deref().is_some_and(expr_susp)
                    || end.as_deref().is_some_and(expr_susp)
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                expr_susp(expr)
                    || postfix.iter().any(|st| match st {
                        ast::ChainStep::Call { arguments, .. } => {
                            arguments.iter().any(|a| expr_susp(&a.value))
                        }
                        ast::ChainStep::Index { index, .. } => expr_susp(index),
                        ast::ChainStep::Slice { start, end, .. } => {
                            start.as_deref().is_some_and(expr_susp)
                                || end.as_deref().is_some_and(expr_susp)
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => false,
                    })
            }
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => expr_susp(condition) || expr_susp(then_value) || expr_susp(else_value),
            ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => xs.iter().any(expr_susp),
            ast::ExprKind::Record {
                ty, base, fields, ..
            } => {
                ty.as_deref().is_some_and(expr_susp)
                    || base.as_deref().is_some_and(expr_susp)
                    || fields
                        .iter()
                        .any(|f| f.value.as_ref().is_some_and(expr_susp))
            }
            ast::ExprKind::Merge { body: block, .. }
            | ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::Block { block, .. }
            | ast::ExprKind::MetaBlock(block) => block_susp(block),
            ast::ExprKind::Return(opt) => opt.as_deref().is_some_and(expr_susp),
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => false,
        }
    }
    match &f.body {
        ast::FunctionBody::Block(b) => block_susp(b),
        ast::FunctionBody::Expression(e) => expr_susp(e),
        ast::FunctionBody::Declaration => false,
    }
}

pub(crate) fn compute_module_suspend_summary(
    ast_mod: &ast::Module,
    src: &str,
) -> ModuleSuspendSummary {
    let mut fns: Vec<&ast::Function> = Vec::new();
    for item in &ast_mod.items {
        match &item.kind {
            ast::ItemKind::Function(f) => fns.push(f),
            ast::ItemKind::Aggregate(agg) => {
                for m in &agg.methods {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push(f);
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                for m in &imp.members {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push(f);
                    }
                }
            }
            ast::ItemKind::Trait(tr) => {
                for m in &tr.members {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push(f);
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

    let count = fns.len();
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::with_capacity(count);
    for (idx, f) in fns.iter().enumerate() {
        by_name.entry(f.name.as_str()).or_default().push(idx);
    }

    let mut may_suspend = vec![false; count];
    let mut worklist: Vec<usize> = Vec::new();
    let mut callers_of: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut idents: HashSet<&str> = HashSet::new();

    for (caller_idx, f) in fns.iter().enumerate() {
        let body = fn_body_text(f, src);
        if body.is_empty() {
            let is_sync = f.with_contract.as_ref().is_some_and(|c| {
                c.items
                    .iter()
                    .any(|it| matches!(it, ast::ContractItem::Sync(_)))
            });
            if matches!(f.body, ast::FunctionBody::Declaration) && !is_sync {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
            continue;
        }
        if fn_directly_suspends(f) {
            may_suspend[caller_idx] = true;
            worklist.push(caller_idx);
        }
        idents.clear();
        collect_body_idents(body, &mut idents);
        for ident in &idents {
            if let Some(callees) = by_name.get(ident) {
                for &callee_idx in callees {
                    if callee_idx != caller_idx {
                        callers_of[callee_idx].push(caller_idx);
                    }
                }
            }
        }
    }

    while let Some(callee_idx) = worklist.pop() {
        for &caller_idx in &callers_of[callee_idx] {
            if !may_suspend[caller_idx] {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
        }
    }

    let mut suspending_fns = HashSet::new();
    for (idx, f) in fns.iter().enumerate() {
        if may_suspend[idx] {
            suspending_fns.insert((*f) as *const ast::Function as usize);
        }
    }
    ModuleSuspendSummary { suspending_fns }
}

fn hash_fn_signature(
    h: &mut FingerprintBuilder,
    f: &ast::Function,
    public: bool,
    attrs: &[ast::Attribute],
    src: &str,
    include_body: bool,
    susp: &ModuleSuspendSummary,
) {
    h.update(b"FN");
    h.update(&[u8::from(public)]);
    hash_attrs(h, attrs, src);
    hash_str(h, &f.name);
    hash_generic_params(h, &f.generics, src);
    h.update(&(f.params.len() as u64).to_le_bytes());
    for p in &f.params {
        hash_str(h, &p.name);
        hash_attrs(h, &p.attributes, src);
        hash_type_ref(h, &p.ty, src);
    }
    if let Some(rt) = &f.return_type {
        h.update(b"1");
        hash_type_ref(h, rt, src);
    } else {
        h.update(b"0");
    }
    if let Some(wc) = &f.with_contract {
        h.update(b"W1");
        hash_span_slice(h, src, wc.span);
    } else {
        h.update(b"W0");
    }
    hash_bound_clauses(h, &f.where_clause, src);
    // Conservative transitive suspend bit (covers private intra-module helpers too).
    let body_has_suspend = susp.may_suspend(f);
    h.update(&[u8::from(body_has_suspend)]);
    if include_body {
        match &f.body {
            ast::FunctionBody::Block(b) => {
                h.update(b"BB");
                hash_span_slice(h, src, b.span);
            }
            ast::FunctionBody::Expression(e) => {
                h.update(b"BE");
                hash_span_slice(h, src, e.span);
            }
            ast::FunctionBody::Declaration => h.update(b"BD"),
        }
    }
}

fn hash_field(h: &mut FingerprintBuilder, f: &ast::Field, src: &str) {
    hash_str(h, &f.name);
    h.update(&[u8::from(f.public)]);
    hash_attrs(h, &f.attributes, src);
    hash_type_ref(h, &f.ty, src);
    if let Some(def) = &f.default {
        h.update(b"1");
        hash_span_slice(h, src, def.span);
    } else {
        h.update(b"0");
    }
}

fn hash_aggregate(
    h: &mut FingerprintBuilder,
    agg: &ast::Aggregate,
    public: bool,
    attrs: &[ast::Attribute],
    src: &str,
    susp: &ModuleSuspendSummary,
) {
    h.update(b"AGG");
    h.update(&[
        u8::from(public),
        match agg.kind {
            ast::AggregateKind::Struct => 0,
        },
    ]);
    hash_attrs(h, attrs, src);
    hash_str(h, &agg.name);
    hash_generic_params(h, &agg.generics, src);
    h.update(&(agg.fields.len() as u64).to_le_bytes());
    for f in &agg.fields {
        hash_field(h, f, src);
    }
    h.update(&(agg.methods.len() as u64).to_le_bytes());
    for m in &agg.methods {
        if let ast::ItemKind::Function(f) = &m.kind {
            let inc_body =
                !agg.generics.is_empty() || !f.generics.is_empty() || fn_is_ct_type_ast(f);
            hash_fn_signature(h, f, m.public, &m.attributes, src, inc_body, susp);
        }
    }
}

fn hash_enum(
    h: &mut FingerprintBuilder,
    en: &ast::EnumDecl,
    public: bool,
    attrs: &[ast::Attribute],
    src: &str,
) {
    h.update(b"EN");
    h.update(&[u8::from(public)]);
    hash_attrs(h, attrs, src);
    hash_str(h, &en.name);
    hash_generic_params(h, &en.generics, src);
    h.update(&(en.variants.len() as u64).to_le_bytes());
    for v in &en.variants {
        hash_str(h, &v.name);
        hash_attrs(h, &v.attributes, src);
        match &v.fields {
            ast::VariantFields::Unit => h.update(b"U"),
            ast::VariantFields::Tuple(fs) => {
                h.update(b"T");
                h.update(&(fs.len() as u64).to_le_bytes());
                for f in fs {
                    hash_type_ref(h, &f.ty, src);
                }
            }
            ast::VariantFields::Record(fs) => {
                h.update(b"R");
                h.update(&(fs.len() as u64).to_le_bytes());
                for f in fs {
                    hash_field(h, f, src);
                }
            }
        }
    }
}

fn hash_trait(
    h: &mut FingerprintBuilder,
    tr: &ast::TraitDecl,
    public: bool,
    attrs: &[ast::Attribute],
    src: &str,
    susp: &ModuleSuspendSummary,
) {
    h.update(b"TR");
    h.update(&[u8::from(public)]);
    hash_attrs(h, attrs, src);
    hash_str(h, &tr.name);
    hash_generic_params(h, &tr.generics, src);
    h.update(&(tr.bounds.len() as u64).to_le_bytes());
    for b in &tr.bounds {
        hash_type_ref(h, b, src);
    }
    h.update(&(tr.members.len() as u64).to_le_bytes());
    for m in &tr.members {
        match &m.kind {
            ast::ItemKind::Function(f) => {
                // Default method bodies affect callers/implementors, so include body.
                hash_fn_signature(h, f, m.public, &m.attributes, src, true, susp);
            }
            ast::ItemKind::TypeAlias(ta) => {
                h.update(b"TA");
                hash_str(h, &ta.name);
                hash_generic_params(h, &ta.generics, src);
                for b in &ta.bounds {
                    hash_type_ref(h, b, src);
                }
                if let Some(v) = &ta.value {
                    h.update(b"1");
                    hash_type_ref(h, v, src);
                } else {
                    h.update(b"0");
                }
            }
            ast::ItemKind::Const(c) => {
                h.update(b"TC");
                hash_str(h, &c.name);
                if let Some(t) = &c.ty {
                    hash_type_ref(h, t, src);
                }
                if let Some(v) = &c.value {
                    hash_span_slice(h, src, v.span);
                }
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Meta(_) => {
                hash_span_slice(h, src, m.span);
            }
        }
    }
}

fn hash_impl(
    h: &mut FingerprintBuilder,
    imp: &ast::ImplBlock,
    attrs: &[ast::Attribute],
    src: &str,
    susp: &ModuleSuspendSummary,
) {
    h.update(b"IMP");
    h.update(&[u8::from(imp.negative)]);
    hash_attrs(h, attrs, src);
    hash_generic_params(h, &imp.generics, src);
    if let Some(tr) = &imp.trait_type {
        h.update(b"1");
        hash_type_ref(h, tr, src);
    } else {
        h.update(b"0");
    }
    hash_type_ref(h, &imp.target, src);
    if let Some(rd) = &imp.receiver_default {
        h.update(b"1");
        hash_str(h, &rd.name);
        hash_type_ref(h, &rd.ty, src);
    } else {
        h.update(b"0");
    }
    hash_bound_clauses(h, &imp.where_clause, src);
    h.update(&(imp.members.len() as u64).to_le_bytes());
    for m in &imp.members {
        match &m.kind {
            ast::ItemKind::Function(f) => {
                let inc_body =
                    !imp.generics.is_empty() || !f.generics.is_empty() || fn_is_ct_type_ast(f);
                hash_fn_signature(h, f, m.public, &m.attributes, src, inc_body, susp);
            }
            ast::ItemKind::TypeAlias(ta) => {
                h.update(b"ITA");
                hash_str(h, &ta.name);
                if let Some(v) = &ta.value {
                    hash_type_ref(h, v, src);
                }
            }
            ast::ItemKind::Const(c) => {
                h.update(b"ITC");
                hash_str(h, &c.name);
                if let Some(t) = &c.ty {
                    hash_type_ref(h, t, src);
                }
                if let Some(v) = &c.value {
                    hash_span_slice(h, src, v.span);
                }
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Meta(_) => {
                hash_span_slice(h, src, m.span);
            }
        }
    }
}

/// Computes the span-offset-independent export signature fingerprint of one module.
pub fn module_export_signature_fp(
    logical_path: &str,
    ast_mod: &ast::Module,
    src: &str,
) -> Fingerprint {
    let susp = compute_module_suspend_summary(ast_mod, src);
    module_export_signature_fp_with_suspend(logical_path, ast_mod, src, &susp)
}

fn module_export_signature_fp_with_suspend(
    logical_path: &str,
    ast_mod: &ast::Module,
    src: &str,
    susp: &ModuleSuspendSummary,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-mod-export-v2\0");
    hash_str(&mut h, logical_path);

    for item in &ast_mod.items {
        match &item.kind {
            ast::ItemKind::Import(imp) => {
                h.update(b"IM");
                hash_path(&mut h, &imp.path);
                if let Some(a) = &imp.alias {
                    h.update(b"1");
                    hash_str(&mut h, a);
                } else {
                    h.update(b"0");
                }
                h.update(&[u8::from(imp.syntax)]);
            }
            ast::ItemKind::Function(f) => {
                if !item.public {
                    // Private non-exported function: its body does NOT affect other modules'
                    // exports directly; any transitive suspend effect is already reflected in
                    // exported callers via `susp`.
                    continue;
                }
                let inc_body = !f.generics.is_empty() || fn_is_ct_type_ast(f);
                hash_fn_signature(
                    &mut h,
                    f,
                    item.public,
                    &item.attributes,
                    src,
                    inc_body,
                    susp,
                );
            }
            ast::ItemKind::Aggregate(agg) => {
                // Hash all aggregates (even private ones may appear in public type aliases or impls).
                hash_aggregate(&mut h, agg, item.public, &item.attributes, src, susp);
            }
            ast::ItemKind::Enum(en) => {
                hash_enum(&mut h, en, item.public, &item.attributes, src);
            }
            ast::ItemKind::Trait(tr) => {
                hash_trait(&mut h, tr, item.public, &item.attributes, src, susp);
            }
            ast::ItemKind::Impl(imp) => {
                hash_impl(&mut h, imp, &item.attributes, src, susp);
            }
            ast::ItemKind::TypeAlias(ta) => {
                h.update(b"TYA");
                h.update(&[u8::from(item.public)]);
                hash_attrs(&mut h, &item.attributes, src);
                hash_str(&mut h, &ta.name);
                hash_generic_params(&mut h, &ta.generics, src);
                for b in &ta.bounds {
                    hash_type_ref(&mut h, b, src);
                }
                if let Some(v) = &ta.value {
                    h.update(b"1");
                    hash_type_ref(&mut h, v, src);
                } else {
                    h.update(b"0");
                }
            }
            ast::ItemKind::Const(c) => {
                // Hash ALL consts (including private consts) because private consts may feed
                // exported array lengths (`[T; N]`) or `pub const` expressions.
                h.update(b"CN");
                h.update(&[u8::from(item.public)]);
                hash_attrs(&mut h, &item.attributes, src);
                hash_str(&mut h, &c.name);
                if let Some(t) = &c.ty {
                    h.update(b"1");
                    hash_type_ref(&mut h, t, src);
                } else {
                    h.update(b"0");
                }
                if let Some(v) = &c.value {
                    h.update(b"1");
                    hash_span_slice(&mut h, src, v.span);
                } else {
                    h.update(b"0");
                }
            }
            ast::ItemKind::Extern { abi, function } => {
                h.update(b"EXT");
                hash_str(&mut h, abi);
                hash_fn_signature(
                    &mut h,
                    function,
                    item.public,
                    &item.attributes,
                    src,
                    false,
                    susp,
                );
            }
            ast::ItemKind::Meta(_) => {
                h.update(b"META");
                hash_span_slice(&mut h, src, item.span);
            }
        }
    }
    h.digest()
}

fn global_coherence_fp(
    modules: &[ModuleInput<'_>],
    source_texts: &[&str],
    suspend_summaries: &[ModuleSuspendSummary],
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-global-coherence-v2\0");
    let empty_susp = ModuleSuspendSummary::default();
    for (i, m) in modules.iter().enumerate() {
        let src = source_texts.get(i).copied().unwrap_or("");
        let susp = suspend_summaries.get(i).unwrap_or(&empty_susp);
        for item in &m.ast.items {
            match &item.kind {
                ast::ItemKind::Trait(tr) => {
                    hash_str(&mut h, &m.path);
                    hash_trait(&mut h, tr, item.public, &item.attributes, src, susp);
                }
                ast::ItemKind::Impl(imp) => {
                    hash_str(&mut h, &m.path);
                    hash_impl(&mut h, imp, &item.attributes, src, susp);
                }
                ast::ItemKind::Extern { abi, function } => {
                    hash_str(&mut h, &m.path);
                    h.update(b"EXT");
                    hash_str(&mut h, abi);
                    hash_fn_signature(
                        &mut h,
                        function,
                        item.public,
                        &item.attributes,
                        src,
                        false,
                        susp,
                    );
                }
                ast::ItemKind::Import(_)
                | ast::ItemKind::Function(_)
                | ast::ItemKind::Aggregate(_)
                | ast::ItemKind::Enum(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }
    h.digest()
}

fn module_has_comptime(ast_mod: &ast::Module) -> bool {
    for item in &ast_mod.items {
        match &item.kind {
            ast::ItemKind::Meta(_) => return true,
            ast::ItemKind::Function(f) => {
                if fn_is_ct_type_ast(f) || fn_body_has_comptime(&f.body) {
                    return true;
                }
            }
            ast::ItemKind::Aggregate(a) => {
                if a.fields.iter().any(|f| {
                    type_ref_mentions_ct_type(&f.ty)
                        || f.default.as_ref().is_some_and(expr_has_comptime)
                }) {
                    return true;
                }
                for m in &a.methods {
                    if let ast::ItemKind::Function(f) = &m.kind
                        && (fn_is_ct_type_ast(f) || fn_body_has_comptime(&f.body))
                    {
                        return true;
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                for m in &imp.members {
                    if let ast::ItemKind::Function(f) = &m.kind
                        && (fn_is_ct_type_ast(f) || fn_body_has_comptime(&f.body))
                    {
                        return true;
                    }
                }
            }
            ast::ItemKind::Trait(tr) => {
                for m in &tr.members {
                    if let ast::ItemKind::Function(f) = &m.kind
                        && (fn_is_ct_type_ast(f) || fn_body_has_comptime(&f.body))
                    {
                        return true;
                    }
                }
            }
            ast::ItemKind::Const(c) => {
                if c.value.as_ref().is_some_and(expr_has_comptime) {
                    return true;
                }
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::TypeAlias(_)
            | ast::ItemKind::Extern { .. } => {}
        }
    }
    false
}

fn fn_body_has_comptime(body: &ast::FunctionBody) -> bool {
    match body {
        ast::FunctionBody::Block(b) => block_has_comptime(b),
        ast::FunctionBody::Expression(e) => expr_has_comptime(e),
        ast::FunctionBody::Declaration => false,
    }
}

fn block_has_comptime(block: &ast::Block) -> bool {
    block.statements.iter().any(stmt_has_comptime)
}

fn stmt_has_comptime(stmt: &ast::Stmt) -> bool {
    match &stmt.kind {
        ast::StmtKind::Binding { value, ty, .. } => {
            ty.as_ref().is_some_and(type_ref_mentions_ct_type) || expr_has_comptime(value)
        }
        ast::StmtKind::Return(e) => e.as_ref().is_some_and(expr_has_comptime),
        ast::StmtKind::Yield(e) => expr_has_comptime(e),
        ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) => false,
        ast::StmtKind::Defer(b)
        | ast::StmtKind::Loop { body: b, .. }
        | ast::StmtKind::Unsafe(b) => block_has_comptime(b),
        ast::StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            cond_has_comptime(condition)
                || block_has_comptime(then_body)
                || else_body.as_ref().is_some_and(|eb| match eb {
                    ast::ElseBranch::Block(b) => block_has_comptime(b),
                    ast::ElseBranch::If(s) => stmt_has_comptime(s),
                })
        }
        ast::StmtKind::While {
            condition, body, ..
        } => cond_has_comptime(condition) || block_has_comptime(body),
        ast::StmtKind::For { iterable, body, .. } => {
            expr_has_comptime(iterable) || block_has_comptime(body)
        }
        ast::StmtKind::Match { value, arms } => {
            expr_has_comptime(value)
                || arms.iter().any(|a| {
                    a.guard.as_ref().is_some_and(expr_has_comptime)
                        || match &a.body {
                            ast::ArrowBody::Expression(ex) => expr_has_comptime(ex),
                            ast::ArrowBody::Block(b) => block_has_comptime(b),
                        }
                })
        }
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::XorAssign { target, value }
        | ast::StmtKind::CoalesceAssign { target, value } => {
            expr_has_comptime(target) || expr_has_comptime(value)
        }
        ast::StmtKind::Expression(e) => expr_has_comptime(e),
        ast::StmtKind::Meta(_) => true,
    }
}

fn cond_has_comptime(c: &ast::Condition) -> bool {
    match c {
        ast::Condition::Expression(e) => expr_has_comptime(e),
        ast::Condition::Let { value, .. } => expr_has_comptime(value),
    }
}

fn chain_step_has_comptime(step: &ast::ChainStep) -> bool {
    match step {
        ast::ChainStep::Member { .. }
        | ast::ChainStep::Propagate { .. }
        | ast::ChainStep::Deref { .. }
        | ast::ChainStep::Borrow { .. }
        | ast::ChainStep::AddrOf { .. }
        | ast::ChainStep::Place { .. } => false,
        ast::ChainStep::Index { index, .. } => expr_has_comptime(index),
        ast::ChainStep::Slice { start, end, .. } => {
            start.as_ref().is_some_and(|x| expr_has_comptime(x))
                || end.as_ref().is_some_and(|x| expr_has_comptime(x))
        }
        ast::ChainStep::Call { arguments, .. } => {
            arguments.iter().any(|a| expr_has_comptime(&a.value))
        }
        ast::ChainStep::TypeApply { arguments, .. } => arguments.iter().any(|a| match a {
            ast::GenericArg::Type(t) => type_ref_mentions_ct_type(t),
            ast::GenericArg::Const(ce) => expr_has_comptime(ce),
            ast::GenericArg::Scope(_) | ast::GenericArg::AssociatedBinding(_) => false,
        }),
    }
}

fn expr_has_comptime(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::MetaBlock(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => true,
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Break(_)
        | ast::ExprKind::Continue(_) => false,
        ast::ExprKind::Return(inner) => inner.as_ref().is_some_and(|e| expr_has_comptime(e)),
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::Place { expr: inner, .. }
        | ast::ExprKind::AddrOf { expr: inner, .. }
        | ast::ExprKind::Propagate { expr: inner }
        | ast::ExprKind::Member { object: inner, .. } => expr_has_comptime(inner),
        ast::ExprKind::OptionalChain { expr, postfix } => {
            expr_has_comptime(expr) || postfix.iter().any(chain_step_has_comptime)
        }
        ast::ExprKind::Ascribed { ty, value } => {
            type_ref_mentions_ct_type(ty) || expr_has_comptime(value)
        }
        ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => es.iter().any(expr_has_comptime),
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
        } => expr_has_comptime(left) || expr_has_comptime(right),
        ast::ExprKind::Slice { object, start, end } => {
            expr_has_comptime(object)
                || start.as_ref().is_some_and(|x| expr_has_comptime(x))
                || end.as_ref().is_some_and(|x| expr_has_comptime(x))
        }
        ast::ExprKind::TypeApply { callee, arguments } => {
            expr_has_comptime(callee)
                || arguments.iter().any(|a| match a {
                    ast::GenericArg::Type(t) => type_ref_mentions_ct_type(t),
                    ast::GenericArg::Const(ce) => expr_has_comptime(ce),
                    ast::GenericArg::Scope(_) | ast::GenericArg::AssociatedBinding(_) => false,
                })
        }
        ast::ExprKind::Call { callee, arguments } => {
            expr_has_comptime(callee) || arguments.iter().any(|a| expr_has_comptime(&a.value))
        }
        ast::ExprKind::Record { ty, base, fields } => {
            ty.as_ref().is_some_and(|t| expr_has_comptime(t))
                || base.as_ref().is_some_and(|b| expr_has_comptime(b))
                || fields
                    .iter()
                    .any(|f| f.value.as_ref().is_some_and(expr_has_comptime))
        }
        ast::ExprKind::Closure { body, .. } => match body {
            ast::ArrowBody::Expression(ex) => expr_has_comptime(ex),
            ast::ArrowBody::Block(b) => block_has_comptime(b),
        },
        ast::ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            expr_has_comptime(condition)
                || expr_has_comptime(then_value)
                || expr_has_comptime(else_value)
        }
        ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::Block { block, .. } => block_has_comptime(block),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => expr_has_comptime(ex),
            ast::GoBody::Block(b) => block_has_comptime(b),
        },
        ast::ExprKind::Select { arms } => arms.iter().any(|arm| {
            expr_has_comptime(&arm.candidate)
                || match &arm.handler {
                    ast::ArrowBody::Expression(ex) => expr_has_comptime(ex),
                    ast::ArrowBody::Block(b) => block_has_comptime(b),
                }
        }),
    }
}

// ---------------------------------------------------------------------------
// Transactional Body IR Function Remapper (prev_module -> curr_module)
// ---------------------------------------------------------------------------

pub(crate) struct PrevModuleIndex<'b> {
    prev_module: &'b Module,
    prev_fn_by_name: HashMap<&'b str, FnId>,
    prev_smap_by_fn: HashMap<FnId, &'b FunctionSourceMap>,
    prev_cert_by_fn: HashMap<FnId, &'b FunctionCertificate>,
}

impl<'b> PrevModuleIndex<'b> {
    pub(crate) fn new(
        prev_module: &'b Module,
        prev_source_map: &'b SourceMap,
        prev_cert: Option<&'b Certificate>,
    ) -> Self {
        let mut prev_fn_by_name = HashMap::with_capacity(prev_module.functions.len());
        for (i, f) in prev_module.functions.iter().enumerate() {
            prev_fn_by_name.insert(f.name.as_str(), FnId::from_index(i));
        }
        let mut prev_smap_by_fn = HashMap::with_capacity(prev_source_map.functions.len());
        for sm in &prev_source_map.functions {
            prev_smap_by_fn.insert(sm.function, sm);
        }
        let mut prev_cert_by_fn = HashMap::new();
        if let Some(cert) = prev_cert {
            prev_cert_by_fn.reserve(cert.functions.len());
            for fc in &cert.functions {
                prev_cert_by_fn.insert(fc.function, fc);
            }
        }
        Self {
            prev_module,
            prev_fn_by_name,
            prev_smap_by_fn,
            prev_cert_by_fn,
        }
    }
}

/// Checks whether a body contains any stackless suspend intrinsic or suspending call (`cancel.is_some()`).
pub(crate) fn body_contains_suspend(body: &Body) -> bool {
    for blk in &body.blocks {
        if let Terminator::Call { callee, cancel, .. } = &blk.terminator
            && (cancel.is_some()
                || matches!(
                    callee,
                    Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::YieldNow
                            | zil_ir::body::IntrinsicOp::TaskScopeWait
                            | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
                            | zil_ir::body::IntrinsicOp::TaskWait
                            | zil_ir::body::IntrinsicOp::TaskCancel
                            | zil_ir::body::IntrinsicOp::SelectRace
                            | zil_ir::body::IntrinsicOp::AsyncBlocking
                            | zil_ir::body::IntrinsicOp::AsyncSleepUntil
                            | zil_ir::body::IntrinsicOp::AsyncWaitI32
                            | zil_ir::body::IntrinsicOp::AsyncWaitI64
                            | zil_ir::body::IntrinsicOp::AsyncWaitTaskScope
                            | zil_ir::body::IntrinsicOp::AsyncIoWait,
                    )
                ))
        {
            return true;
        }
    }
    false
}

/// Attempts to reuse `prev_module`'s lowered `Body`, `FunctionSourceMap`, and
/// optional candidate `FunctionCertificate` for root function `curr_fn_id`
/// (canonical name `fn_name`) in `mono`.
///
/// Returns `Some(remapped_cert)` when the body & source map were reused cleanly,
/// or `None` after rolling back cleanly so the caller runs normal `infer_fn` +
/// `Mono::lower_fn`.
pub(crate) fn try_reuse_root_fn(
    prev_idx: &PrevModuleIndex<'_>,
    fn_name: &str,
    curr_fn_id: FnId,
    curr_root_by_name: &HashMap<String, FnId>,
    curr_adt_by_name: &HashMap<String, AdtId>,
    curr_foreign_by_sym: &HashMap<String, ForeignId>,
    mono: &mut Mono<'_, '_, '_>,
) -> Option<Option<FunctionCertificate>> {
    let &prev_fn_id = prev_idx.prev_fn_by_name.get(fn_name)?;
    let prev_smap = prev_idx.prev_smap_by_fn.get(&prev_fn_id)?;
    let prev_fn = &prev_idx.prev_module.functions[prev_fn_id.index()];
    if prev_fn.body.closure.is_some() || !prev_fn.body.captures.is_empty() {
        return None;
    }

    let checkpoint_statics = mono.module.statics.len();
    let checkpoint_smaps = mono.source_map.functions.len();

    let mut remapper = FnRemapper {
        prev: prev_idx.prev_module,
        curr_root_by_name,
        curr_adt_by_name,
        curr_foreign_by_sym,
        ty_map: HashMap::new(),
        args_map: HashMap::new(),
        adt_verified: HashMap::new(),
        mono,
    };

    let Some(remapped_sig) = remapper.remap_fn_sig(&prev_fn.sig) else {
        remapper.rollback(checkpoint_statics, checkpoint_smaps);
        return None;
    };
    if remapped_sig != remapper.mono.module.functions[curr_fn_id.index()].sig {
        remapper.rollback(checkpoint_statics, checkpoint_smaps);
        return None;
    }
    let Some(remapped_body) = remapper.remap_body(&prev_fn.body) else {
        remapper.rollback(checkpoint_statics, checkpoint_smaps);
        return None;
    };
    let Some(remapped_smap) = remapper.remap_source_map(prev_smap, curr_fn_id) else {
        remapper.rollback(checkpoint_statics, checkpoint_smaps);
        return None;
    };
    let remapped_cert = prev_idx
        .prev_cert_by_fn
        .get(&prev_fn_id)
        .and_then(|prev_fc| remapper.remap_fn_cert(prev_fc, curr_fn_id));

    remapper.mono.module.functions[curr_fn_id.index()].body = remapped_body;
    remapper.mono.source_map.functions.push(remapped_smap);
    Some(remapped_cert)
}

struct FnRemapper<'m, 'c, 'a, 'e, 'b> {
    prev: &'b Module,
    curr_root_by_name: &'b HashMap<String, FnId>,
    curr_adt_by_name: &'b HashMap<String, AdtId>,
    curr_foreign_by_sym: &'b HashMap<String, ForeignId>,
    ty_map: HashMap<TyId, TyId>,
    args_map: HashMap<ArgsId, ArgsId>,
    adt_verified: HashMap<AdtId, AdtId>,
    mono: &'m mut Mono<'c, 'a, 'e>,
}

impl<'m, 'c, 'a, 'e, 'b> FnRemapper<'m, 'c, 'a, 'e, 'b> {
    fn rollback(&mut self, checkpoint_statics: usize, checkpoint_smaps: usize) {
        self.mono.module.statics.truncate(checkpoint_statics);
        self.mono.source_map.functions.truncate(checkpoint_smaps);
    }

    fn remap_adt_id(&mut self, prev_id: AdtId) -> Option<AdtId> {
        if let Some(&mapped) = self.adt_verified.get(&prev_id) {
            return Some(mapped);
        }
        let prev_def: &AdtDef = self.prev.tys.adt(prev_id);
        let &curr_id = self.curr_adt_by_name.get(&prev_def.name)?;
        // Tentatively insert before checking fields to handle recursive ADT references cleanly.
        self.adt_verified.insert(prev_id, curr_id);
        let curr_def = self.mono.module.tys.adt(curr_id).clone();
        if prev_def.kind != curr_def.kind
            || prev_def.type_params != curr_def.type_params
            || prev_def.region_params != curr_def.region_params
            || prev_def.user_drop != curr_def.user_drop
            || prev_def.variants.len() != curr_def.variants.len()
        {
            self.adt_verified.remove(&prev_id);
            return None;
        }
        for (pv, cv) in prev_def.variants.iter().zip(curr_def.variants.iter()) {
            if pv.name != cv.name || pv.fields.len() != cv.fields.len() {
                self.adt_verified.remove(&prev_id);
                return None;
            }
            for (pf, cf) in pv.fields.iter().zip(cv.fields.iter()) {
                if pf.name != cf.name {
                    self.adt_verified.remove(&prev_id);
                    return None;
                }
                let Some(remapped_ty) = self.remap_ty(pf.ty) else {
                    self.adt_verified.remove(&prev_id);
                    return None;
                };
                if remapped_ty != cf.ty {
                    self.adt_verified.remove(&prev_id);
                    return None;
                }
            }
        }
        Some(curr_id)
    }

    fn remap_args(&mut self, prev_args: ArgsId) -> Option<ArgsId> {
        if let Some(&mapped) = self.args_map.get(&prev_args) {
            return Some(mapped);
        }
        let pa = self.prev.tys.args(prev_args);
        let mut tys = Vec::with_capacity(pa.tys.len());
        for &t in &pa.tys {
            tys.push(self.remap_ty(t)?);
        }
        let regions = pa.regions.clone();
        let curr_args = self
            .mono
            .module
            .tys
            .intern_args(GenericArgs { tys, regions });
        self.args_map.insert(prev_args, curr_args);
        Some(curr_args)
    }

    fn remap_ty(&mut self, prev_ty: TyId) -> Option<TyId> {
        if let Some(&mapped) = self.ty_map.get(&prev_ty) {
            return Some(mapped);
        }
        let kind = match self.prev.tys.kind(prev_ty) {
            TyKind::Unit => TyKind::Unit,
            TyKind::Bool => TyKind::Bool,
            TyKind::Never => TyKind::Never,
            TyKind::Int(i) => TyKind::Int(*i),
            TyKind::Float(f) => TyKind::Float(*f),
            TyKind::Adt { adt, args } => {
                let curr_adt = self.remap_adt_id(*adt)?;
                let curr_args = self.remap_args(*args)?;
                TyKind::Adt {
                    adt: curr_adt,
                    args: curr_args,
                }
            }
            TyKind::Tuple(ts) => {
                let mut out = Vec::with_capacity(ts.len());
                for &t in ts {
                    out.push(self.remap_ty(t)?);
                }
                TyKind::Tuple(out)
            }
            TyKind::Array { element, length } => TyKind::Array {
                element: self.remap_ty(*element)?,
                length: *length,
            },
            TyKind::Slice(elem) => TyKind::Slice(self.remap_ty(*elem)?),
            TyKind::Ref {
                region,
                mutability,
                pointee,
            } => TyKind::Ref {
                region: *region,
                mutability: *mutability,
                pointee: self.remap_ty(*pointee)?,
            },
            TyKind::RawPtr { write, pointee } => TyKind::RawPtr {
                write: *write,
                pointee: self.remap_ty(*pointee)?,
            },
            TyKind::ScopePtr {
                region,
                addr,
                pointee,
            } => TyKind::ScopePtr {
                region: *region,
                addr: *addr,
                pointee: self.remap_ty(*pointee)?,
            },
            TyKind::ErrorUnion { ok, err } => TyKind::ErrorUnion {
                ok: self.remap_ty(*ok)?,
                err: self.remap_ty(*err)?,
            },
            TyKind::FnPtr { params, result } => {
                let mut out = Vec::with_capacity(params.len());
                for &p in params {
                    out.push(self.remap_ty(p)?);
                }
                TyKind::FnPtr {
                    params: out,
                    result: self.remap_ty(*result)?,
                }
            }
            // Bail out cleanly for closures/dyn so fresh Mono creates ClosureDef/DynImpl tables identically.
            TyKind::Closure { .. } | TyKind::Dyn { .. } | TyKind::BoxDyn { .. } => return None,
            TyKind::Param(p) => TyKind::Param(*p),
            TyKind::Opaque(o) => {
                let remapped = match o {
                    zil_ir::body::OpaqueTy::Pool { element } => zil_ir::body::OpaqueTy::Pool {
                        element: self.remap_ty(*element)?,
                    },
                    zil_ir::body::OpaqueTy::Vec { element } => zil_ir::body::OpaqueTy::Vec {
                        element: self.remap_ty(*element)?,
                    },
                    zil_ir::body::OpaqueTy::Cell { inner } => zil_ir::body::OpaqueTy::Cell {
                        inner: self.remap_ty(*inner)?,
                    },
                    zil_ir::body::OpaqueTy::Mutex { payload } => zil_ir::body::OpaqueTy::Mutex {
                        payload: self.remap_ty(*payload)?,
                    },
                    zil_ir::body::OpaqueTy::MutexGuard { region, payload } => {
                        zil_ir::body::OpaqueTy::MutexGuard {
                            region: *region,
                            payload: self.remap_ty(*payload)?,
                        }
                    }
                    zil_ir::body::OpaqueTy::ForeignCallback { params, result } => {
                        let mut out = Vec::with_capacity(params.len());
                        for &p in params {
                            out.push(self.remap_ty(p)?);
                        }
                        zil_ir::body::OpaqueTy::ForeignCallback {
                            params: out,
                            result: self.remap_ty(*result)?,
                        }
                    }
                    zil_ir::body::OpaqueTy::AsyncTask { region, result } => {
                        zil_ir::body::OpaqueTy::AsyncTask {
                            region: *region,
                            result: self.remap_ty(*result)?,
                        }
                    }
                    zil_ir::body::OpaqueTy::AsyncTaskReservation { region, result } => {
                        zil_ir::body::OpaqueTy::AsyncTaskReservation {
                            region: *region,
                            result: self.remap_ty(*result)?,
                        }
                    }
                    zil_ir::body::OpaqueTy::ForeignHandle
                    | zil_ir::body::OpaqueTy::CVoid
                    | zil_ir::body::OpaqueTy::CWideString
                    | zil_ir::body::OpaqueTy::SyncCell(_)
                    | zil_ir::body::OpaqueTy::ScopeArena { .. }
                    | zil_ir::body::OpaqueTy::PoolKey { .. }
                    | zil_ir::body::OpaqueTy::AsyncTaskScope { .. }
                    | zil_ir::body::OpaqueTy::AsyncTaskGroup => o.clone(),
                };
                TyKind::Opaque(remapped)
            }
        };
        let curr_ty = self.mono.module.tys.intern(kind);
        self.mono.ensure_instance_pub(curr_ty);
        self.ty_map.insert(prev_ty, curr_ty);
        Some(curr_ty)
    }

    fn remap_fn_sig(&mut self, sig: &FnSig) -> Option<FnSig> {
        let mut params = Vec::with_capacity(sig.params.len());
        for &p in &sig.params {
            params.push(self.remap_ty(p)?);
        }
        let result = self.remap_ty(sig.result)?;
        let role = match sig.role {
            FnRole::Normal => FnRole::Normal,
            FnRole::Drop(adt) => FnRole::Drop(self.remap_adt_id(adt)?),
            FnRole::Abandon(adt) => FnRole::Abandon(self.remap_adt_id(adt)?),
            FnRole::LinearMethod(adt) => FnRole::LinearMethod(self.remap_adt_id(adt)?),
            FnRole::DynSlotImpl { .. } => return None,
        };
        Some(FnSig {
            params,
            result,
            type_params: sig.type_params,
            region_params: sig.region_params,
            role,
            resume_mode: sig.resume_mode,
            state_contracts: sig.state_contracts.clone(),
        })
    }

    fn remap_fn_id(&mut self, prev_id: FnId) -> Option<FnId> {
        let prev_fn = self.prev.functions.get(prev_id.index())?;
        let &curr_id = self.curr_root_by_name.get(&prev_fn.name)?;
        let remapped_sig = self.remap_fn_sig(&prev_fn.sig)?;
        if remapped_sig != self.mono.module.functions[curr_id.index()].sig {
            return None;
        }
        Some(curr_id)
    }

    fn remap_foreign_id(&mut self, prev_id: ForeignId) -> Option<ForeignId> {
        let prev_f = self.prev.foreigns.get(prev_id.index())?;
        let &curr_id = self.curr_foreign_by_sym.get(&prev_f.symbol)?;
        let curr_f = self.mono.module.foreigns.get(curr_id.index())?.clone();
        if prev_f.abi != curr_f.abi
            || prev_f.params.len() != curr_f.params.len()
            || prev_f.noescape_params != curr_f.noescape_params
            || prev_f.callback_role != curr_f.callback_role
            || prev_f.thread_async_driver_transfer != curr_f.thread_async_driver_transfer
        {
            return None;
        }
        for (&pp, &cp) in prev_f.params.iter().zip(curr_f.params.iter()) {
            if self.remap_ty(pp)? != cp {
                return None;
            }
        }
        if self.remap_ty(prev_f.result)? != curr_f.result {
            return None;
        }
        Some(curr_id)
    }

    fn remap_static_id(&mut self, prev_id: StaticId) -> Option<StaticId> {
        let bytes = self.prev.statics.get(prev_id.index())?.clone();
        let curr_id = StaticId(self.mono.module.statics.len() as u32);
        self.mono.module.statics.push(bytes);
        Some(curr_id)
    }

    fn remap_field_ref(&mut self, f: FieldRef) -> Option<FieldRef> {
        Some(FieldRef {
            adt: self.remap_adt_id(f.adt)?,
            variant: f.variant,
            field: f.field,
            args: self.remap_args(f.args)?,
        })
    }

    fn remap_place(&mut self, p: &Place) -> Option<Place> {
        let mut projections = Vec::with_capacity(p.projections.len());
        for proj in &p.projections {
            let rp = match *proj {
                Projection::Field(fr) => Projection::Field(self.remap_field_ref(fr)?),
                Projection::TupleField(i) => Projection::TupleField(i),
                Projection::ErrorArm(ok) => Projection::ErrorArm(ok),
                Projection::Index(l) => Projection::Index(l),
                Projection::ConstIndex(i) => Projection::ConstIndex(i),
                Projection::Deref => Projection::Deref,
                Projection::CompactDeref(l) => Projection::CompactDeref(l),
            };
            projections.push(rp);
        }
        Some(Place {
            root: p.root,
            projections,
        })
    }

    fn remap_operand(&mut self, op: &Operand) -> Option<Operand> {
        match op {
            Operand::Copy(p) => Some(Operand::Copy(self.remap_place(p)?)),
            Operand::Move(p) => Some(Operand::Move(self.remap_place(p)?)),
            Operand::Const(c) => Some(Operand::Const(*c)),
            Operand::Pooled(_) => None,
        }
    }

    fn remap_rvalue(&mut self, rv: &Rvalue) -> Option<Rvalue> {
        Some(match rv {
            Rvalue::Use(op) => Rvalue::Use(self.remap_operand(op)?),
            Rvalue::Ref {
                region,
                mutability,
                place,
            } => Rvalue::Ref {
                region: *region,
                mutability: *mutability,
                place: self.remap_place(place)?,
            },
            Rvalue::AddrOf { write, place } => Rvalue::AddrOf {
                write: *write,
                place: self.remap_place(place)?,
            },
            Rvalue::PtrCast { operand, to } => Rvalue::PtrCast {
                operand: self.remap_operand(operand)?,
                to: self.remap_ty(*to)?,
            },
            Rvalue::PtrAdd { ptr, count } => Rvalue::PtrAdd {
                ptr: self.remap_operand(ptr)?,
                count: self.remap_operand(count)?,
            },
            Rvalue::SliceRef {
                region,
                mutability,
                place,
                start,
                end,
            } => Rvalue::SliceRef {
                region: *region,
                mutability: *mutability,
                place: self.remap_place(place)?,
                start: match start {
                    Some(s) => Some(self.remap_operand(s)?),
                    None => None,
                },
                end: match end {
                    Some(e) => Some(self.remap_operand(e)?),
                    None => None,
                },
            },
            Rvalue::Aggregate { kind, operands } => {
                let rkind = match kind {
                    AggregateKind::Tuple => AggregateKind::Tuple,
                    AggregateKind::Adt { adt, variant, args } => AggregateKind::Adt {
                        adt: self.remap_adt_id(*adt)?,
                        variant: *variant,
                        args: self.remap_args(*args)?,
                    },
                    AggregateKind::Array { element } => AggregateKind::Array {
                        element: self.remap_ty(*element)?,
                    },
                    AggregateKind::Closure { .. } => return None,
                };
                let mut rops = Vec::with_capacity(operands.len());
                for o in operands {
                    rops.push(self.remap_operand(o)?);
                }
                Rvalue::Aggregate {
                    kind: rkind,
                    operands: rops,
                }
            }
            Rvalue::ErrorUnion { ok, value, ty } => Rvalue::ErrorUnion {
                ok: *ok,
                value: self.remap_operand(value)?,
                ty: self.remap_ty(*ty)?,
            },
            Rvalue::Unary { op, operand } => Rvalue::Unary {
                op: *op,
                operand: self.remap_operand(operand)?,
            },
            Rvalue::Binary { op, lhs, rhs } => Rvalue::Binary {
                op: *op,
                lhs: self.remap_operand(lhs)?,
                rhs: self.remap_operand(rhs)?,
            },
            Rvalue::Convert { operand, to } => Rvalue::Convert {
                operand: self.remap_operand(operand)?,
                to: self.remap_ty(*to)?,
            },
            Rvalue::Discriminant(p) => Rvalue::Discriminant(self.remap_place(p)?),
            Rvalue::ErrorArm(p) => Rvalue::ErrorArm(self.remap_place(p)?),
            Rvalue::Len(p) => Rvalue::Len(self.remap_place(p)?),
            Rvalue::FnRef(fid) => Rvalue::FnRef(self.remap_fn_id(*fid)?),
            Rvalue::ForeignFnRef(fid) => Rvalue::ForeignFnRef(self.remap_foreign_id(*fid)?),
            Rvalue::StaticUtf(sid) => Rvalue::StaticUtf(self.remap_static_id(*sid)?),
        })
    }

    fn remap_body(&mut self, body: &Body) -> Option<Body> {
        let mut locals = Vec::with_capacity(body.locals.len());
        for l in &body.locals {
            locals.push(LocalDecl {
                ty: self.remap_ty(l.ty)?,
                name: l.name.clone(),
            });
        }
        let result = self.remap_ty(body.result)?;
        let mut drop_flags = Vec::with_capacity(body.drop_flags.len());
        for df in &body.drop_flags {
            drop_flags.push(DropFlag {
                flag: df.flag,
                place: self.remap_place(&df.place)?,
            });
        }
        let mut blocks = Vec::with_capacity(body.blocks.len());
        for blk in &body.blocks {
            let mut instructions = Vec::with_capacity(blk.instructions.len());
            for inst in &blk.instructions {
                let kind = match &inst.kind {
                    InstructionKind::Assign { dest, value } => InstructionKind::Assign {
                        dest: self.remap_place(dest)?,
                        value: self.remap_rvalue(value)?,
                    },
                    InstructionKind::Drop { place } => InstructionKind::Drop {
                        place: self.remap_place(place)?,
                    },
                    InstructionKind::Abandon { place } => InstructionKind::Abandon {
                        place: self.remap_place(place)?,
                    },
                    InstructionKind::Replace { place, value, old } => InstructionKind::Replace {
                        place: self.remap_place(place)?,
                        value: self.remap_operand(value)?,
                        old: *old,
                    },
                    InstructionKind::Swap { left, right } => InstructionKind::Swap {
                        left: self.remap_place(left)?,
                        right: self.remap_place(right)?,
                    },
                    InstructionKind::StorageLive(l) => InstructionKind::StorageLive(*l),
                    InstructionKind::StorageDead(l) => InstructionKind::StorageDead(*l),
                    InstructionKind::ScopeEnter(s) => InstructionKind::ScopeEnter(*s),
                    InstructionKind::ScopeExit { scope, exit } => InstructionKind::ScopeExit {
                        scope: *scope,
                        exit: *exit,
                    },
                    InstructionKind::UnsafeEnter => InstructionKind::UnsafeEnter,
                    InstructionKind::UnsafeExit => InstructionKind::UnsafeExit,
                    InstructionKind::SyncEnter => InstructionKind::SyncEnter,
                    InstructionKind::SyncExit => InstructionKind::SyncExit,
                    InstructionKind::RegisterDefer { scope, closure } => {
                        InstructionKind::RegisterDefer {
                            scope: *scope,
                            closure: self.remap_operand(closure)?,
                        }
                    }
                };
                instructions.push(Instruction {
                    kind,
                    span: inst.span,
                });
            }
            let terminator = match &blk.terminator {
                Terminator::Goto { target } => Terminator::Goto { target: *target },
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => Terminator::Switch {
                    discr: self.remap_operand(discr)?,
                    arms: arms.clone(),
                    otherwise: *otherwise,
                },
                Terminator::Return { value } => Terminator::Return {
                    value: self.remap_operand(value)?,
                },
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    cancel,
                } => {
                    let rcallee = match callee {
                        Callee::Direct(fid) => Callee::Direct(self.remap_fn_id(*fid)?),
                        Callee::Indirect(op) => Callee::Indirect(self.remap_operand(op)?),
                        Callee::Closure { closure, mode } => Callee::Closure {
                            closure: self.remap_place(closure)?,
                            mode: *mode,
                        },
                        Callee::DynSlot { object, slot } => Callee::DynSlot {
                            object: self.remap_operand(object)?,
                            slot: *slot,
                        },
                        Callee::Foreign(fid) => Callee::Foreign(self.remap_foreign_id(*fid)?),
                        Callee::Intrinsic(op) => Callee::Intrinsic(*op),
                    };
                    let mut rargs = Vec::with_capacity(args.len());
                    for a in args {
                        rargs.push(self.remap_operand(a)?);
                    }
                    Terminator::Call {
                        callee: rcallee,
                        args: rargs,
                        dest: self.remap_place(dest)?,
                        target: *target,
                        cancel: *cancel,
                    }
                }
                Terminator::Assert {
                    cond,
                    expected,
                    target,
                    trap,
                } => Terminator::Assert {
                    cond: self.remap_operand(cond)?,
                    expected: *expected,
                    target: *target,
                    trap: *trap,
                },
                Terminator::Unreachable => Terminator::Unreachable,
                Terminator::Trap(t) => Terminator::Trap(*t),
            };
            blocks.push(Block {
                instructions,
                terminator,
                terminator_span: blk.terminator_span,
            });
        }
        Some(Body {
            param_count: body.param_count,
            locals,
            captures: Vec::new(),
            closure: None,
            result,
            param_env: body.param_env.clone(),
            drop_flags,
            blocks,
        })
    }

    fn remap_source_map(
        &mut self,
        prev_smap: &FunctionSourceMap,
        curr_fn_id: FnId,
    ) -> Option<FunctionSourceMap> {
        let mut relations = Vec::with_capacity(prev_smap.relations.len());
        for rel in &prev_smap.relations {
            let r = match rel {
                SourceRelation::Binding { node, local } => SourceRelation::Binding {
                    node: *node,
                    local: *local,
                },
                SourceRelation::FieldSelect { node, field, at } => SourceRelation::FieldSelect {
                    node: *node,
                    field: self.remap_field_ref(*field)?,
                    at: *at,
                },
                SourceRelation::Evaluation { node, ordinal, at } => SourceRelation::Evaluation {
                    node: *node,
                    ordinal: *ordinal,
                    at: *at,
                },
                SourceRelation::ResourceOp { node, at } => SourceRelation::ResourceOp {
                    node: *node,
                    at: *at,
                },
            };
            relations.push(r);
        }
        Some(FunctionSourceMap {
            function: curr_fn_id,
            declaration: prev_smap.declaration,
            relations,
            spans: prev_smap.spans.clone(),
        })
    }

    fn remap_fn_cert(
        &mut self,
        prev_cert: &FunctionCertificate,
        curr_fn_id: FnId,
    ) -> Option<FunctionCertificate> {
        let mut invariants = Vec::with_capacity(prev_cert.invariants.len());
        for inv in &prev_cert.invariants {
            let mut init = Vec::with_capacity(inv.init.len());
            for pi in &inv.init {
                init.push(PlaceInit {
                    place: self.remap_place(&pi.place)?,
                    state: pi.state,
                });
            }
            let mut variants = Vec::with_capacity(inv.variants.len());
            for vc in &inv.variants {
                variants.push(VariantClaim {
                    place: self.remap_place(&vc.place)?,
                    variant: vc.variant,
                });
            }
            let mut tags = Vec::with_capacity(inv.tags.len());
            for tc in &inv.tags {
                tags.push(TagClaim {
                    local: tc.local,
                    place: self.remap_place(&tc.place)?,
                });
            }
            let mut flags = Vec::with_capacity(inv.flags.len());
            for fc in &inv.flags {
                flags.push(FlagClaim {
                    flag: fc.flag,
                    place: self.remap_place(&fc.place)?,
                });
            }
            let mut scope_owners = Vec::with_capacity(inv.scope_owners.len());
            for sc in &inv.scope_owners {
                scope_owners.push(zil_ir::body::ScopeOwnerClaim {
                    place: self.remap_place(&sc.place)?,
                    identity: sc.identity,
                });
            }
            invariants.push(BlockInvariant {
                block: inv.block,
                init,
                variants,
                tags,
                flags,
                loans: inv.loans.clone(),
                neq: inv.neq.clone(),
                scope_owners,
                ptr_scopes: inv.ptr_scopes.clone(),
                live_scopes: inv.live_scopes.clone(),
                merge_parents: inv.merge_parents.clone(),
            });
        }
        Some(FunctionCertificate {
            function: curr_fn_id,
            invariants,
        })
    }
}

/// Helper used by [`crate::lower_program_incremental`] to pre-populate non-generic
/// root functions and ADTs in `mono` so reused bodies can resolve callees & ADTs.
pub(crate) struct PreRegistered {
    pub(crate) root_fn_ids: Vec<Option<FnId>>,
    pub(crate) root_by_name: HashMap<String, FnId>,
    pub(crate) adt_by_name: HashMap<String, AdtId>,
    pub(crate) foreign_by_sym: HashMap<String, ForeignId>,
    pub(crate) roots: Vec<(String, FnId)>,
}

pub(crate) fn pre_register_non_generic_items(
    mono: &mut Mono<'_, '_, '_>,
    is_ct_type: &[bool],
) -> PreRegistered {
    let mut adt_by_name = HashMap::new();
    for i in 0..mono.items.adts.len() {
        let decl = &mono.items.adts[i];
        if decl.generics.is_empty()
            && let Some(id) = mono.adt_id_pub(crate::ty::AdtRef(i as u32), Span::default())
        {
            adt_by_name.insert(mono.module.tys.adt(id).name.clone(), id);
        }
    }
    let mut foreign_by_sym = HashMap::new();
    for (i, f) in mono.module.foreigns.iter().enumerate() {
        foreign_by_sym.insert(f.symbol.clone(), ForeignId(i as u32));
    }
    let mut root_fn_ids = vec![None; mono.items.fns.len()];
    let mut root_by_name = HashMap::new();
    let mut roots = Vec::new();
    for i in 0..mono.items.fns.len() {
        let is_non_generic = mono.items.fns[i].generics.is_empty();
        let ct_only = is_ct_type.get(i).copied().unwrap_or(false);
        let span = mono.items.fns[i].ast.span;
        let name = mono.items.fns[i].name.clone();
        let role = mono.items.fns[i].role;
        if is_non_generic
            && !ct_only
            && let Some(id) = mono.register_root_without_queue(FnRef(i as u32), span)
        {
            root_fn_ids[i] = Some(id);
            root_by_name.insert(name.clone(), id);
            if role == FnRoleSpec::Normal {
                roots.push((name, id));
            }
        }
    }
    PreRegistered {
        root_fn_ids,
        root_by_name,
        adt_by_name,
        foreign_by_sym,
        roots,
    }
}

#[allow(dead_code)]
fn _keep_imports(_: (OpLocation, Function)) {}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn parse_mod(src: &str) -> ast::Module {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "test.zil", src);
        zil_syntax::parse(&unit)
            .into_result()
            .expect("parse test module")
    }

    #[test]
    fn private_const_and_private_helper_suspend_change_export_sig_fp() {
        let src_const_a = "const N: usize = 4\npub struct Buf { pub data: [i64; N] }\n";
        let src_const_b = "const N: usize = 8\npub struct Buf { pub data: [i64; N] }\n";
        let m_a = parse_mod(src_const_a);
        let m_b = parse_mod(src_const_b);
        assert_ne!(
            module_export_signature_fp("leaf", &m_a, src_const_a),
            module_export_signature_fp("leaf", &m_b, src_const_b),
            "changing private const N must change export_sig_fp"
        );

        let src_pure_a = "fn deep(x: i64) -> i64 { return x + 1 }\nfn mid(x: i64) -> i64 { return deep(x) }\npub fn api(x: i64) -> i64 { return mid(x) }\n";
        let src_pure_b = "fn deep(x: i64) -> i64 { return x + 2 }\nfn mid(x: i64) -> i64 { return deep(x) }\npub fn api(x: i64) -> i64 { return mid(x) }\n";
        let src_susp = "fn deep(x: i64) -> i64 { yield_now()\n return x + 2 }\nfn mid(x: i64) -> i64 { return deep(x) }\npub fn api(x: i64) -> i64 { return mid(x) }\n";
        let mp_a = parse_mod(src_pure_a);
        let mp_b = parse_mod(src_pure_b);
        let ms = parse_mod(src_susp);
        let fp_pure_a = module_export_signature_fp("leaf", &mp_a, src_pure_a);
        let fp_pure_b = module_export_signature_fp("leaf", &mp_b, src_pure_b);
        let fp_susp = module_export_signature_fp("leaf", &ms, src_susp);
        assert_eq!(
            fp_pure_a, fp_pure_b,
            "pure private helper edit must preserve export_sig_fp"
        );
        assert_ne!(
            fp_pure_a, fp_susp,
            "adding yield_now inside private transitive helper must change export_sig_fp"
        );
    }

    #[test]
    fn tarjan_scc_dep_records_handles_deep_chain_and_cycles_linearly() {
        let n = 5_000usize;
        let base_src = "pub fn f(x: i64) -> i64 { return x + 1 }\n";
        let edited_sig_src = "pub fn f(x: i64, y: i64) -> i64 { return x + y }\n";
        let base_ast = parse_mod(base_src);
        let edited_ast = parse_mod(edited_sig_src);

        let paths: Vec<String> = (0..n).map(|i| format!("m{i:04}")).collect();
        let file_ids: Vec<u32> = (0..n as u32).collect();
        let text_fps: Vec<Fingerprint> =
            (0..n).map(|i| Fingerprint::of(&i.to_le_bytes())).collect();
        let source_texts: Vec<&str> = vec![base_src; n];
        // Deep chain 0 -> 1 -> 2 -> ... -> 4999 plus a 3-cycle at (4997, 4998, 4999 -> 4997).
        let mut import_edges: Vec<Vec<usize>> = (0..n)
            .map(|i| if i + 1 < n { vec![i + 1] } else { Vec::new() })
            .collect();
        import_edges[n - 1].push(n - 3);

        let build_inputs = |override_idx: Option<usize>| {
            (0..n)
                .map(|i| ModuleInput {
                    path: paths[i].clone(),
                    ast: if override_idx == Some(i) {
                        &edited_ast
                    } else {
                        &base_ast
                    },
                })
                .collect::<Vec<_>>()
        };

        let inputs_a = build_inputs(None);
        let rec_a = compute_module_dep_records(
            &inputs_a,
            &file_ids,
            &text_fps,
            &source_texts,
            &import_edges,
        );
        assert_eq!(rec_a.len(), n);

        // Mutate the deepest sink module (4999)'s export signature: every ancestor 0..n must change dep_iface_fp!
        let inputs_b = build_inputs(Some(n - 1));
        let mut texts_b = source_texts.clone();
        texts_b[n - 1] = edited_sig_src;
        let rec_b =
            compute_module_dep_records(&inputs_b, &file_ids, &text_fps, &texts_b, &import_edges);

        assert_ne!(
            rec_a[0].dep_iface_fp, rec_b[0].dep_iface_fp,
            "root of 5000-deep chain must observe sink export signature change"
        );
        assert_ne!(
            rec_a[n - 3].dep_iface_fp,
            rec_b[n - 3].dep_iface_fp,
            "cycle member must observe peer export signature change"
        );
        // Meanwhile, mutating module 0's signature must NOT perturb module 100's dep_iface_fp!
        let inputs_c = build_inputs(Some(0));
        let mut texts_c = source_texts;
        texts_c[0] = edited_sig_src;
        let rec_c =
            compute_module_dep_records(&inputs_c, &file_ids, &text_fps, &texts_c, &import_edges);
        assert_eq!(
            rec_a[100].dep_iface_fp, rec_c[100].dep_iface_fp,
            "downstream module must stay invariant when upstream root changes"
        );
    }
}
