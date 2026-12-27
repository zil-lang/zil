//! Module export-signature dependency fingerprinting and incremental Body IR reuse.
//!
//! ## Soundness & Invariants
//! 1. `export_sig_fp(M)` hashes every externally visible declaration of `M`
//!    without depending on byte offsets (`Span`s), so adding/removing lines inside
//!    a private function or non-generic, non-scoped, non-suspending `pub fn` body
//!    does NOT perturb `export_sig_fp(M)`, while derived body effects (`may_suspend`,
//!    polymorphic suspend conditions, `enters_serial`) are always included, and
//!    scoped or borrow-pinning/borrow-returning exported functions conservatively
//!    hash their own body plus same-module reachable callees (strictly linear `O(AST)`).
//! 2. `CoherenceIndex` partitions all `impl` blocks across the program into fine-grained
//!    per-trait, per-type, and blanket-member coherence buckets so adding/editing an
//!    unrelated trait or inherent `impl` does NOT invalidate modules that do not reach
//!    that trait, type, or member name.
//! 3. `dep_iface_fp(M)` hashes `(module_coherence_fp(M), transitive_imports(M) -> decl_export_fp)`.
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
use crate::incremental_coherence::{CoherenceIndex, is_primitive_scalar_name};
use crate::items::FnRoleSpec;
use crate::suspend_summary::{
    ModuleSuspendSummary, compute_module_suspend_summary, compute_program_suspend_summaries,
};
use crate::thir::FnRef;
use std::collections::{HashMap, HashSet};
use zil_base::{Fingerprint, FingerprintBuilder, NodeId, Span};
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
/// in strictly linear `O(V + E)` time via iterative Tarjan SCC condensation,
/// combined with fine-grained per-trait / per-type coherence buckets.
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
    compute_module_dep_records_with_coherence(
        modules,
        file_ids,
        text_fps,
        source_texts,
        import_edges,
    )
    .0
}

/// Opaque per-module suspend summaries returned alongside module dependency
/// records so observed-dependency tracking can reuse them without re-walking
/// every module AST.
pub struct ProgramSuspendSummaries(pub(crate) Vec<crate::suspend_summary::ModuleSuspendSummary>);

struct CachedModuleExportFp {
    ast: std::sync::Weak<ast::Module>,
    text_fp: Fingerprint,
    susp: crate::suspend_summary::ModuleSuspendSummary,
    export_fp: Fingerprint,
    decl_fp: Fingerprint,
    has_comptime: bool,
    priv_callees: std::sync::Arc<ModulePrivateCallees>,
}

/// Session-scoped accelerator caching per-module `(export_fp, decl_fp, has_comptime)`
/// keyed by exact immutable `Arc<ast::Module>` identity (`Weak` upgrade + `Arc::ptr_eq`),
/// logical path, `text_fp`, and exact [`ModuleSuspendSummary`] equality.
#[derive(Default)]
pub struct ModuleExportFpCache {
    entries: HashMap<(usize, String), CachedModuleExportFp>,
}

impl ModuleExportFpCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Computes both [`ModuleDepRecord`]s and per-module fine-grained coherence
/// fingerprints (`CoherenceIndex`) in a single linear pass.
pub fn compute_module_dep_records_with_coherence(
    modules: &[ModuleInput<'_>],
    file_ids: &[u32],
    text_fps: &[Fingerprint],
    source_texts: &[&str],
    import_edges: &[Vec<usize>],
) -> (Vec<ModuleDepRecord>, Vec<Fingerprint>) {
    let (recs, cohs, _) = compute_module_dep_records_with_coherence_and_suspend(
        modules,
        file_ids,
        text_fps,
        source_texts,
        import_edges,
    );
    (recs, cohs)
}

/// Computes [`ModuleDepRecord`]s, per-module fine-grained coherence fingerprints,
/// and reusable [`ProgramSuspendSummaries`] in a single linear pass.
pub fn compute_module_dep_records_with_coherence_and_suspend(
    modules: &[ModuleInput<'_>],
    file_ids: &[u32],
    text_fps: &[Fingerprint],
    source_texts: &[&str],
    import_edges: &[Vec<usize>],
) -> (
    Vec<ModuleDepRecord>,
    Vec<Fingerprint>,
    ProgramSuspendSummaries,
) {
    compute_module_dep_records_cached(
        modules,
        &[],
        file_ids,
        text_fps,
        source_texts,
        import_edges,
        None,
    )
}

/// Computes [`ModuleDepRecord`]s, per-module coherence fingerprints, and
/// [`ProgramSuspendSummaries`], reusing cached per-module export/decl digests
/// when `ast_arcs[i]` is the exact same immutable `Arc<ast::Module>` allocation
/// with identical `text_fp` and identical [`ModuleSuspendSummary`].
#[allow(clippy::too_many_arguments)]
pub fn compute_module_dep_records_cached(
    modules: &[ModuleInput<'_>],
    ast_arcs: &[std::sync::Arc<ast::Module>],
    file_ids: &[u32],
    text_fps: &[Fingerprint],
    source_texts: &[&str],
    import_edges: &[Vec<usize>],
    mut cache: Option<&mut ModuleExportFpCache>,
) -> (
    Vec<ModuleDepRecord>,
    Vec<Fingerprint>,
    ProgramSuspendSummaries,
) {
    let n = modules.len();
    let suspend_summaries = compute_program_suspend_summaries(modules);
    let mut priv_callees: Vec<Option<std::sync::Arc<ModulePrivateCallees>>> = Vec::with_capacity(n);
    let mut export_fps = Vec::with_capacity(n);
    let mut decl_export_fps = Vec::with_capacity(n);
    let mut has_comptimes = Vec::with_capacity(n);

    for (i, m) in modules.iter().enumerate() {
        let src = source_texts.get(i).copied().unwrap_or("");
        let ast_arc = ast_arcs.get(i);
        let cached_hit = if let (Some(arc), Some(c)) = (ast_arc, cache.as_deref()) {
            let ptr_key = std::sync::Arc::as_ptr(arc) as usize;
            c.entries
                .get(&(ptr_key, m.path.clone()))
                .filter(|e| {
                    e.text_fp == text_fps[i]
                        && e.ast
                            .upgrade()
                            .is_some_and(|a| std::sync::Arc::ptr_eq(&a, arc))
                        && e.susp == suspend_summaries[i]
                })
                .map(|e| {
                    (
                        e.export_fp,
                        e.decl_fp,
                        e.has_comptime,
                        std::sync::Arc::clone(&e.priv_callees),
                    )
                })
        } else {
            None
        };

        if let Some((exp_fp, decl_fp, has_ct, pcal)) = cached_hit {
            export_fps.push(exp_fp);
            decl_export_fps.push(decl_fp);
            has_comptimes.push(has_ct);
            priv_callees.push(Some(pcal));
        } else {
            let pcal = std::sync::Arc::new(ModulePrivateCallees::build(m.ast, src));
            let (exp_fp, decl_fp) =
                module_export_and_decl_fps(&m.path, m.ast, src, &suspend_summaries[i], &pcal);
            let has_ct = module_has_comptime(m.ast);
            if let (Some(arc), Some(c)) = (ast_arc, cache.as_deref_mut()) {
                if c.entries.len() >= 1024 {
                    c.entries.retain(|_, v| v.ast.strong_count() > 0);
                    if c.entries.len() >= 1024 {
                        c.entries.clear();
                    }
                }
                let ptr_key = std::sync::Arc::as_ptr(arc) as usize;
                c.entries.insert(
                    (ptr_key, m.path.clone()),
                    CachedModuleExportFp {
                        ast: std::sync::Arc::downgrade(arc),
                        text_fp: text_fps[i],
                        susp: suspend_summaries[i].clone(),
                        export_fp: exp_fp,
                        decl_fp,
                        has_comptime: has_ct,
                        priv_callees: std::sync::Arc::clone(&pcal),
                    },
                );
            }
            export_fps.push(exp_fp);
            decl_export_fps.push(decl_fp);
            has_comptimes.push(has_ct);
            priv_callees.push(Some(pcal));
        }
    }

    let coherence = CoherenceIndex::build(modules, source_texts, &suspend_summaries, &priv_callees);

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
    //    Uses `decl_export_fps` (non-`impl` declarations) so unrelated `impl` blocks
    //    inside an imported module are isolated into fine-grained coherence buckets.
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
        he.update(b"zil-scc-export-v3\0");
        he.update(&(sccs[scc_id].len() as u64).to_le_bytes());
        for &u in &sccs[scc_id] {
            hash_str(&mut he, &modules[u].path);
            he.update(&decl_export_fps[u].0);
        }
        he.update(&(child_sccs.len() as u64).to_le_bytes());
        for &c in &child_sccs {
            he.update(&scc_export_fp[c].0);
        }
        scc_export_fp[scc_id] = he.digest();

        let mut ht = FingerprintBuilder::new();
        ht.update(b"zil-scc-text-v3\0");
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

    // 3. Per-module dep_iface_fp combines fine-grained per-trait / per-type coherence,
    //    sorted direct imports (each carrying its entire transitive SCC non-impl export
    //    digest), and if the module belongs to a cycle (SCC size > 1), its own SCC digest.
    let mut records = Vec::with_capacity(n);
    let mut coherence_fps = Vec::with_capacity(n);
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

        let mod_coherence = coherence.module_coherence_fp(i);
        coherence_fps.push(mod_coherence);

        let mut h = FingerprintBuilder::new();
        h.update(b"zil-mod-dep-v3\0");
        h.update(&mod_coherence.0);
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
            h.update(&decl_export_fps[d].0);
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

    (
        records,
        coherence_fps,
        ProgramSuspendSummaries(suspend_summaries),
    )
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

pub(crate) fn hash_str(h: &mut FingerprintBuilder, s: &str) {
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
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter().any(type_ref_mentions_ct_type)
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            params.iter().any(type_ref_mentions_ct_type) || type_ref_mentions_ct_type(result)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_mentions_ct_type(ok) || type_ref_mentions_ct_type(err)
        }
        ast::TypeKind::Dyn { .. } | ast::TypeKind::Wildcard => false,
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

fn type_ref_has_anon_bound(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::AnonymousBound(_) => true,
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            args.iter().any(|a| match a {
                ast::GenericArg::Type(t) => type_ref_has_anon_bound(t),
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
        | ast::TypeKind::ForScope { ty: inner, .. } => type_ref_has_anon_bound(inner),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            ts.iter().any(type_ref_has_anon_bound)
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            params.iter().any(type_ref_has_anon_bound) || type_ref_has_anon_bound(result)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_has_anon_bound(ok) || type_ref_has_anon_bound(err)
        }
        ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn fn_has_anon_bound(f: &ast::Function) -> bool {
    f.return_type.as_ref().is_some_and(type_ref_has_anon_bound)
        || f.params.iter().any(|p| type_ref_has_anon_bound(&p.ty))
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
        ast::TypeKind::AnonymousBound(ts) => {
            h.update(b"TAB");
            h.update(&(ts.len() as u64).to_le_bytes());
            for t in ts {
                hash_type_ref(h, t, src);
            }
        }
        ast::TypeKind::Callable {
            mode,
            params,
            result,
        } => {
            h.update(b"TC");
            let tag = match mode {
                ast::CallableMode::Shared => b'S',
                ast::CallableMode::Exclusive => b'E',
                ast::CallableMode::Once => b'O',
            };
            h.update(&[tag]);
            h.update(&(params.len() as u64).to_le_bytes());
            for p in params {
                hash_type_ref(h, p, src);
            }
            hash_type_ref(h, result, src);
        }
        ast::TypeKind::Wildcard => {
            h.update(b"TW");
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

fn collect_type_param_names<'a>(gs: &'a [ast::GenericParam], out: &mut Vec<&'a str>) {
    for g in gs {
        if matches!(g.kind, ast::GenericParamKind::Type(_)) {
            out.push(g.name.as_str());
        }
    }
}

fn generic_arg_can_have_polymorphic_suspend(
    a: &ast::GenericArg,
    generic_type_params: &[&str],
) -> bool {
    match a {
        ast::GenericArg::Type(t) => type_ref_can_have_polymorphic_suspend(t, generic_type_params),
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => {
                type_ref_can_have_polymorphic_suspend(value, generic_type_params)
            }
            ast::DynBindingKind::Constant { ty, .. } => {
                type_ref_can_have_polymorphic_suspend(ty, generic_type_params)
            }
            ast::DynBindingKind::Method { arguments, .. } => arguments
                .iter()
                .any(|arg| generic_arg_can_have_polymorphic_suspend(arg, generic_type_params)),
        },
        ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => false,
    }
}

fn type_ref_can_have_polymorphic_suspend(ty: &ast::TypeRef, generic_type_params: &[&str]) -> bool {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            if path
                .first()
                .is_some_and(|head| generic_type_params.contains(&head.as_str()))
            {
                return true;
            }
            args.iter()
                .any(|a| generic_arg_can_have_polymorphic_suspend(a, generic_type_params))
        }
        ast::TypeKind::Ref { ty: inner, .. }
        | ast::TypeKind::ScopePtr { ty: inner, .. }
        | ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Optional { ty: inner }
        | ast::TypeKind::Array { element: inner, .. } => {
            type_ref_can_have_polymorphic_suspend(inner, generic_type_params)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_can_have_polymorphic_suspend(ok, generic_type_params)
                || type_ref_can_have_polymorphic_suspend(err, generic_type_params)
        }
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => ts
            .iter()
            .any(|t| type_ref_can_have_polymorphic_suspend(t, generic_type_params)),
        ast::TypeKind::Dyn { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => true,
        ast::TypeKind::ForeignFunction { .. } | ast::TypeKind::Wildcard => false,
    }
}

fn has_type_or_const_generics(gs: &[ast::GenericParam]) -> bool {
    gs.iter()
        .any(|g| !matches!(g.kind, ast::GenericParamKind::Scope))
}

fn has_scope_generics(gs: &[ast::GenericParam]) -> bool {
    gs.iter()
        .any(|g| matches!(g.kind, ast::GenericParamKind::Scope))
}

pub(crate) fn attrs_has_inline(attrs: &[ast::Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path.last().map(String::as_str) == Some("inline"))
}

fn contract_has_scope_clause(c: &ast::Contract) -> bool {
    c.items.iter().any(|item| match item {
        ast::ContractItem::Sync(_) | ast::ContractItem::Trust(_) => false,
        ast::ContractItem::Access(acc) => match acc.scope {
            ast::AccessTarget::Scope(_) => true,
            ast::AccessTarget::SelfReceiver => false,
        },
    })
}

fn generic_arg_mentions_scope(arg: &ast::GenericArg) -> bool {
    match arg {
        ast::GenericArg::Scope(_) => true,
        ast::GenericArg::Type(t) => type_ref_mentions_scope(t),
        ast::GenericArg::Const(_) => false,
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => type_ref_mentions_scope(value),
            ast::DynBindingKind::Constant { ty, .. } => type_ref_mentions_scope(ty),
            ast::DynBindingKind::Method { arguments, .. } => {
                arguments.iter().any(generic_arg_mentions_scope)
            }
        },
    }
}

fn type_ref_mentions_scope(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::ScopePtr { .. } | ast::TypeKind::ForScope { .. } => true,
        ast::TypeKind::Named { args, .. } | ast::TypeKind::Dyn { args, .. } => {
            args.iter().any(generic_arg_mentions_scope)
        }
        ast::TypeKind::Ref {
            ty: inner, source, ..
        } => source.is_some() || type_ref_mentions_scope(inner),
        ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Array { element: inner, .. }
        | ast::TypeKind::Optional { ty: inner } => type_ref_mentions_scope(inner),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) | ast::TypeKind::AnonymousBound(ts) => {
            ts.iter().any(type_ref_mentions_scope)
        }
        ast::TypeKind::Function {
            params,
            result,
            contract,
        } => {
            params.iter().any(type_ref_mentions_scope)
                || type_ref_mentions_scope(result)
                || contract.as_ref().is_some_and(contract_has_scope_clause)
        }
        ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            params.iter().any(type_ref_mentions_scope) || type_ref_mentions_scope(result)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_mentions_scope(ok) || type_ref_mentions_scope(err)
        }
        ast::TypeKind::Wildcard => false,
        ast::TypeKind::MetaEval(_) | ast::TypeKind::MetaSplice(_) | ast::TypeKind::MetaBlock(_) => {
            true
        }
    }
}

fn type_ref_is_primitive_scalar(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            args.is_empty() && path.len() == 1 && is_primitive_scalar_name(path[0].as_str())
        }
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => {
            type_ref_is_primitive_scalar(inner)
        }
        ast::TypeKind::Tuple(ts) => ts.is_empty(),
        // Thin function pointers are non-capturing code addresses and cannot carry borrows or
        // domain handles in their runtime value (any scope in their signature is already caught by
        // `type_ref_mentions_scope`).
        ast::TypeKind::Function { .. } | ast::TypeKind::ForeignFunction { .. } => true,
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Array { .. }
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

fn generic_arg_may_carry_borrow(arg: &ast::GenericArg) -> bool {
    match arg {
        ast::GenericArg::Scope(_) => true,
        ast::GenericArg::Type(t) => type_ref_may_carry_borrow(t),
        ast::GenericArg::Const(_) => false,
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => type_ref_may_carry_borrow(value),
            ast::DynBindingKind::Constant { ty, .. } => type_ref_may_carry_borrow(ty),
            ast::DynBindingKind::Method { arguments, .. } => {
                arguments.iter().any(generic_arg_may_carry_borrow)
            }
        },
    }
}

fn type_ref_may_carry_borrow(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Ref { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => true,
        ast::TypeKind::Named { args, .. } => args.iter().any(generic_arg_may_carry_borrow),
        ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner)
        | ast::TypeKind::Array { element: inner, .. }
        | ast::TypeKind::Optional { ty: inner } => type_ref_may_carry_borrow(inner),
        ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
            ts.iter().any(type_ref_may_carry_borrow)
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            type_ref_may_carry_borrow(ok) || type_ref_may_carry_borrow(err)
        }
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Wildcard => false,
    }
}

/// Strictly linear `O(AST + V + E)` intra-module call graph digest index.
///
/// Each function's span-independent text is hashed ONCE into a 32-byte digest,
/// cycles are condensed via iterative Tarjan SCC, and each SCC's transitive
/// callee digest is memoized bottom-up in reverse topological order. Lookups
/// from `hash_fn_signature` are `O(1)` (writing one 32-byte digest).
#[derive(Default)]
pub(crate) struct ModulePrivateCallees {
    ptr_to_idx: HashMap<usize, usize>,
    scc_of: Vec<usize>,
    scc_digest: Vec<Fingerprint>,
}

#[derive(Clone, Copy)]
enum CalleeRef<'a> {
    TopName(&'a str),
    AnyMethod(&'a str),
    ImportedTypeMethod(&'a str),
}

fn collect_pat_bound_names<'a>(pat: &'a ast::Pattern, out: &mut HashSet<&'a str>) {
    match &pat.kind {
        ast::PatternKind::Name(name) => {
            out.insert(name.as_str());
        }
        ast::PatternKind::BindRef { pattern, .. }
        | ast::PatternKind::BindSome { pattern }
        | ast::PatternKind::Deref { pattern, .. }
        | ast::PatternKind::ErrorArm { pattern, .. } => {
            collect_pat_bound_names(pattern, out);
        }
        ast::PatternKind::Tuple(ps) | ast::PatternKind::Constructor { arguments: ps, .. } => {
            for p in ps {
                collect_pat_bound_names(p, out);
            }
        }
        ast::PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                collect_pat_bound_names(&f.pattern, out);
            }
        }
        ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
    }
}

fn collect_expr_bound_names<'a>(e: &'a ast::Expr, out: &mut HashSet<&'a str>) {
    match &e.kind {
        ast::ExprKind::Closure { params, body, .. } => {
            for p in params {
                out.insert(p.name.as_str());
            }
            collect_expr_bound_names(body, out);
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            if let ast::Condition::Let { pattern, value } = &**condition {
                collect_pat_bound_names(pattern, out);
                collect_expr_bound_names(value, out);
            }
            collect_block_bound_names(then_body, out);
            if let Some(eb) = else_body {
                collect_expr_bound_names(eb, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            if let ast::Condition::Let { pattern, value } = &**condition {
                collect_pat_bound_names(pattern, out);
                collect_expr_bound_names(value, out);
            }
            collect_block_bound_names(body, out);
        }
        ast::ExprKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            collect_pat_bound_names(pattern, out);
            collect_expr_bound_names(iterable, out);
            collect_block_bound_names(body, out);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_expr_bound_names(value, out);
            for a in arms {
                collect_pat_bound_names(&a.pattern, out);
                if let Some(g) = &a.guard {
                    collect_expr_bound_names(g, out);
                }
                collect_expr_bound_names(&a.body, out);
            }
        }
        ast::ExprKind::Select { arms } => {
            for a in arms {
                collect_pat_bound_names(&a.pattern, out);
                collect_expr_bound_names(&a.candidate, out);
                collect_expr_bound_names(&a.handler, out);
            }
        }
        ast::ExprKind::Merge { body, .. }
        | ast::ExprKind::SyncBlock { block: body }
        | ast::ExprKind::SerialBlock { body, .. }
        | ast::ExprKind::Block { block: body, .. }
        | ast::ExprKind::Loop { body, .. }
        | ast::ExprKind::Unsafe(body)
        | ast::ExprKind::MetaBlock { block: body, .. } => collect_block_bound_names(body, out),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => collect_expr_bound_names(ex, out),
            ast::GoBody::Block(b) => collect_block_bound_names(b, out),
        },
        ast::ExprKind::Call { callee, arguments } => {
            collect_expr_bound_names(callee, out);
            for a in arguments {
                collect_expr_bound_names(&a.value, out);
            }
        }
        ast::ExprKind::Group(x)
        | ast::ExprKind::Not { expr: x }
        | ast::ExprKind::Neg { expr: x }
        | ast::ExprKind::Borrow { expr: x, .. }
        | ast::ExprKind::Deref { expr: x }
        | ast::ExprKind::Place { expr: x, .. }
        | ast::ExprKind::AddrOf { expr: x, .. }
        | ast::ExprKind::Propagate { expr: x }
        | ast::ExprKind::Ascribed { value: x, .. }
        | ast::ExprKind::TypeApply { callee: x, .. }
        | ast::ExprKind::NumericCast { expr: x, .. }
        | ast::ExprKind::Member { object: x, .. } => collect_expr_bound_names(x, out),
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
            collect_expr_bound_names(left, out);
            collect_expr_bound_names(right, out);
        }
        ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
            for x in es {
                collect_expr_bound_names(x, out);
            }
        }
        ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
            if let Some(x) = opt {
                collect_expr_bound_names(x, out);
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_bound_names(expr, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Index { index, .. } => collect_expr_bound_names(index, out),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_bound_names(s, out);
                        }
                        if let Some(en) = end {
                            collect_expr_bound_names(en, out);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_bound_names(&a.value, out);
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
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_bound_names(object, out);
            if let Some(s) = start {
                collect_expr_bound_names(s, out);
            }
            if let Some(en) = end {
                collect_expr_bound_names(en, out);
            }
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_bound_names(t, out);
            }
            if let Some(b) = base {
                collect_expr_bound_names(b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_bound_names(v, out);
                }
            }
        }
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

fn collect_block_bound_names<'a>(block: &'a ast::Block, out: &mut HashSet<&'a str>) {
    for stmt in &block.statements {
        match &stmt.kind {
            ast::StmtKind::Binding { pattern, value, .. } => {
                collect_pat_bound_names(pattern, out);
                collect_expr_bound_names(value, out);
            }
            ast::StmtKind::Discard(value) | ast::StmtKind::Expression { expr: value, .. } => {
                collect_expr_bound_names(value, out);
            }
            ast::StmtKind::Defer(b) => collect_block_bound_names(b, out),
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                collect_expr_bound_names(target, out);
                collect_expr_bound_names(value, out);
            }
            ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_expr_bound_names(tail, out);
    }
}

fn collect_fn_shadowed_names<'a>(f: &'a ast::Function, out: &mut HashSet<&'a str>) {
    for p in &f.params {
        out.insert(p.name.as_str());
    }
    match &f.body {
        ast::FunctionBody::Block(b) => collect_block_bound_names(b, out),
        ast::FunctionBody::Expression(e) => collect_expr_bound_names(e, out),
        ast::FunctionBody::Declaration => {}
    }
}

fn impl_targets_local_nominal_type(
    imp: &ast::ImplBlock,
    local_nominal_types: &HashSet<&str>,
) -> bool {
    if imp.trait_type.is_some() {
        return false;
    }
    if let ast::TypeKind::Named { path, .. } = &imp.target.kind
        && path.len() == 1
    {
        return local_nominal_types.contains(path[0].as_str());
    }
    false
}

impl ModulePrivateCallees {
    pub(crate) fn build<'a>(ast_mod: &'a ast::Module, src: &str) -> Self {
        let mut import_aliases: HashSet<&'a str> = HashSet::new();
        let mut local_nominal_types: HashSet<&'a str> = HashSet::new();
        for item in &ast_mod.items {
            match &item.kind {
                ast::ItemKind::Import(imp) => {
                    if let Some(alias) = imp
                        .alias
                        .as_deref()
                        .or_else(|| imp.path.last().map(String::as_str))
                    {
                        import_aliases.insert(alias);
                    }
                }
                ast::ItemKind::Aggregate(agg) => {
                    local_nominal_types.insert(agg.name.as_str());
                }
                ast::ItemKind::Enum(en) => {
                    local_nominal_types.insert(en.name.as_str());
                }
                ast::ItemKind::Function(_)
                | ast::ItemKind::Trait(_)
                | ast::ItemKind::Impl(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Meta(_) => {}
            }
        }

        let mut fns: Vec<&'a ast::Function> = Vec::new();
        let mut ptr_to_idx: HashMap<usize, usize> = HashMap::new();
        let mut top_fn_idxs: HashMap<&'a str, Vec<usize>> = HashMap::new();
        let mut local_inherent_method_idxs: HashMap<&'a str, Vec<usize>> = HashMap::new();
        let mut other_method_idxs: HashMap<&'a str, Vec<usize>> = HashMap::new();

        let mut push_fn = |f: &'a ast::Function, kind: u8| {
            let idx = fns.len();
            fns.push(f);
            ptr_to_idx.insert((f as *const ast::Function) as usize, idx);
            match kind {
                0 => top_fn_idxs.entry(f.name.as_str()).or_default().push(idx),
                1 => local_inherent_method_idxs
                    .entry(f.name.as_str())
                    .or_default()
                    .push(idx),
                _ => other_method_idxs
                    .entry(f.name.as_str())
                    .or_default()
                    .push(idx),
            }
        };

        for item in &ast_mod.items {
            match &item.kind {
                ast::ItemKind::Function(f) => push_fn(f, 0),
                ast::ItemKind::Aggregate(agg) => {
                    for m in &agg.methods {
                        if let ast::ItemKind::Function(f) = &m.kind {
                            push_fn(f, 1);
                        }
                    }
                }
                ast::ItemKind::Impl(imp) => {
                    let kind = if impl_targets_local_nominal_type(imp, &local_nominal_types) {
                        1
                    } else {
                        2
                    };
                    for m in &imp.members {
                        if let ast::ItemKind::Function(f) = &m.kind {
                            push_fn(f, kind);
                        }
                    }
                }
                ast::ItemKind::Trait(tr) => {
                    for m in &tr.members {
                        if let ast::ItemKind::Function(f) = &m.kind {
                            push_fn(f, 2);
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

        let n = fns.len();
        let mut own_fn_digest = Vec::with_capacity(n);
        let mut direct_callees = Vec::with_capacity(n);
        let mut refs_buf: Vec<CalleeRef<'a>> = Vec::new();
        let mut shadowed: HashSet<&'a str> = HashSet::new();
        for f in &fns {
            let mut hf = FingerprintBuilder::new();
            hf.update(b"zil-mod-fn-v1\0");
            hash_span_slice(&mut hf, src, f.span);
            own_fn_digest.push(hf.digest());

            refs_buf.clear();
            shadowed.clear();
            collect_fn_shadowed_names(f, &mut shadowed);
            collect_fn_referenced_names(&f.body, &import_aliases, &shadowed, &mut refs_buf);
            let mut edges: Vec<usize> = Vec::new();
            for cref in &refs_buf {
                match *cref {
                    CalleeRef::TopName(name) => {
                        if let Some(targets) = top_fn_idxs.get(name) {
                            edges.extend_from_slice(targets);
                        }
                    }
                    CalleeRef::AnyMethod(name) => {
                        if let Some(targets) = local_inherent_method_idxs.get(name) {
                            edges.extend_from_slice(targets);
                        }
                        if let Some(targets) = other_method_idxs.get(name) {
                            edges.extend_from_slice(targets);
                        }
                    }
                    CalleeRef::ImportedTypeMethod(name) => {
                        if let Some(targets) = other_method_idxs.get(name) {
                            edges.extend_from_slice(targets);
                        }
                    }
                }
            }
            edges.sort_unstable();
            edges.dedup();
            direct_callees.push(edges);
        }

        // Iterative Tarjan SCC in O(V + E), emitting SCCs in reverse topological order
        // (sink SCCs first so every outgoing child SCC has a smaller id).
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
                let edges = direct_callees[v].as_slice();
                if frame.edge_idx < edges.len() {
                    let w = edges[frame.edge_idx];
                    frame.edge_idx += 1;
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

        // Bottom-up 32-byte memoized SCC digest computation in O(V + E).
        let num_sccs = sccs.len();
        let mut scc_min_node = vec![usize::MAX; num_sccs];
        let mut scc_digest = vec![Fingerprint::ZERO; num_sccs];
        let mut child_sccs: Vec<usize> = Vec::new();

        for scc_id in 0..num_sccs {
            sccs[scc_id].sort_unstable();
            if let Some(&first) = sccs[scc_id].first() {
                scc_min_node[scc_id] = first;
            }
            child_sccs.clear();
            for &u in &sccs[scc_id] {
                for &w in &direct_callees[u] {
                    let child = scc_of[w];
                    if child != scc_id {
                        child_sccs.push(child);
                    }
                }
            }
            child_sccs.sort_unstable_by_key(|&c| scc_min_node[c]);
            child_sccs.dedup();

            let mut hs = FingerprintBuilder::new();
            hs.update(b"zil-callee-scc-v1\0");
            hs.update(&(sccs[scc_id].len() as u64).to_le_bytes());
            for &u in &sccs[scc_id] {
                hs.update(&own_fn_digest[u].0);
            }
            hs.update(&(child_sccs.len() as u64).to_le_bytes());
            for &c in &child_sccs {
                hs.update(&scc_digest[c].0);
            }
            scc_digest[scc_id] = hs.digest();
        }

        Self {
            ptr_to_idx,
            scc_of,
            scc_digest,
        }
    }

    fn hash_reachable_callees(&self, root: &ast::Function, h: &mut FingerprintBuilder) {
        let Some(&root_idx) = self
            .ptr_to_idx
            .get(&((root as *const ast::Function) as usize))
        else {
            h.update(b"RC0");
            return;
        };
        h.update(b"RC2");
        h.update(&self.scc_digest[self.scc_of[root_idx]].0);
    }
}

fn is_unshadowed_import_alias_expr(
    e: &ast::Expr,
    import_aliases: &HashSet<&str>,
    shadowed: &HashSet<&str>,
) -> bool {
    matches!(
        &e.kind,
        ast::ExprKind::Name(alias)
            if import_aliases.contains(alias.as_str()) && !shadowed.contains(alias.as_str())
    )
}

fn is_unshadowed_imported_type_expr(
    e: &ast::Expr,
    import_aliases: &HashSet<&str>,
    shadowed: &HashSet<&str>,
) -> bool {
    if let ast::ExprKind::Member { object, .. } = &e.kind {
        return is_unshadowed_import_alias_expr(object, import_aliases, shadowed);
    }
    if let ast::ExprKind::TypeApply { callee, .. } = &e.kind {
        return is_unshadowed_imported_type_expr(callee, import_aliases, shadowed);
    }
    false
}

fn collect_fn_referenced_names<'a>(
    body: &'a ast::FunctionBody,
    import_aliases: &HashSet<&'a str>,
    shadowed: &HashSet<&'a str>,
    out: &mut Vec<CalleeRef<'a>>,
) {
    match body {
        ast::FunctionBody::Block(b) => {
            collect_block_referenced_names(b, import_aliases, shadowed, out)
        }
        ast::FunctionBody::Expression(e) => {
            collect_expr_referenced_names(e, import_aliases, shadowed, out)
        }
        ast::FunctionBody::Declaration => {}
    }
}

fn collect_block_referenced_names<'a>(
    block: &'a ast::Block,
    import_aliases: &HashSet<&'a str>,
    shadowed: &HashSet<&'a str>,
    out: &mut Vec<CalleeRef<'a>>,
) {
    for stmt in &block.statements {
        collect_stmt_referenced_names(stmt, import_aliases, shadowed, out);
    }
    if let Some(tail) = &block.tail {
        collect_expr_referenced_names(tail, import_aliases, shadowed, out);
    }
}

fn collect_stmt_referenced_names<'a>(
    stmt: &'a ast::Stmt,
    import_aliases: &HashSet<&'a str>,
    shadowed: &HashSet<&'a str>,
    out: &mut Vec<CalleeRef<'a>>,
) {
    match &stmt.kind {
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Discard(value)
        | ast::StmtKind::Expression { expr: value, .. } => {
            collect_expr_referenced_names(value, import_aliases, shadowed, out)
        }
        ast::StmtKind::Defer(b) => collect_block_referenced_names(b, import_aliases, shadowed, out),
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::XorAssign { target, value }
        | ast::StmtKind::CoalesceAssign { target, value } => {
            collect_expr_referenced_names(target, import_aliases, shadowed, out);
            collect_expr_referenced_names(value, import_aliases, shadowed, out);
        }
        ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
    }
}

fn collect_cond_referenced_names<'a>(
    cond: &'a ast::Condition,
    import_aliases: &HashSet<&'a str>,
    shadowed: &HashSet<&'a str>,
    out: &mut Vec<CalleeRef<'a>>,
) {
    match cond {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_expr_referenced_names(e, import_aliases, shadowed, out);
        }
    }
}

fn collect_expr_referenced_names<'a>(
    e: &'a ast::Expr,
    import_aliases: &HashSet<&'a str>,
    shadowed: &HashSet<&'a str>,
    out: &mut Vec<CalleeRef<'a>>,
) {
    match &e.kind {
        ast::ExprKind::Name(n) => out.push(CalleeRef::TopName(n.as_str())),
        ast::ExprKind::ReceiverMember(n) => out.push(CalleeRef::AnyMethod(n.as_str())),
        ast::ExprKind::Member { object, member } => {
            if is_unshadowed_import_alias_expr(object, import_aliases, shadowed) {
                return;
            }
            if is_unshadowed_imported_type_expr(object, import_aliases, shadowed) {
                match member {
                    ast::MemberName::Name(s) | ast::MemberName::Constrained { name: s, .. } => {
                        out.push(CalleeRef::ImportedTypeMethod(s.as_str()));
                    }
                    ast::MemberName::TupleIndex(_) => {}
                }
                return;
            }
            match member {
                ast::MemberName::Name(s) | ast::MemberName::Constrained { name: s, .. } => {
                    out.push(CalleeRef::AnyMethod(s.as_str()));
                }
                ast::MemberName::TupleIndex(_) => {}
            }
            collect_expr_referenced_names(object, import_aliases, shadowed, out);
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_referenced_names(expr, import_aliases, shadowed, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Member { member, .. } => match member {
                        ast::MemberName::Name(s) | ast::MemberName::Constrained { name: s, .. } => {
                            out.push(CalleeRef::AnyMethod(s.as_str()));
                        }
                        ast::MemberName::TupleIndex(_) => {}
                    },
                    ast::ChainStep::Index { index, .. } => {
                        collect_expr_referenced_names(index, import_aliases, shadowed, out);
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_referenced_names(s, import_aliases, shadowed, out);
                        }
                        if let Some(en) = end {
                            collect_expr_referenced_names(en, import_aliases, shadowed, out);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_referenced_names(&a.value, import_aliases, shadowed, out);
                        }
                    }
                    ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Propagate { .. }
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
        | ast::ExprKind::Propagate { expr: x }
        | ast::ExprKind::Ascribed { value: x, .. }
        | ast::ExprKind::TypeApply { callee: x, .. }
        | ast::ExprKind::NumericCast { expr: x, .. } => {
            collect_expr_referenced_names(x, import_aliases, shadowed, out)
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
            collect_expr_referenced_names(left, import_aliases, shadowed, out);
            collect_expr_referenced_names(right, import_aliases, shadowed, out);
        }
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_referenced_names(object, import_aliases, shadowed, out);
            if let Some(s) = start {
                collect_expr_referenced_names(s, import_aliases, shadowed, out);
            }
            if let Some(en) = end {
                collect_expr_referenced_names(en, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            collect_expr_referenced_names(callee, import_aliases, shadowed, out);
            for a in arguments {
                collect_expr_referenced_names(&a.value, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
            for x in es {
                collect_expr_referenced_names(x, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_expr_referenced_names(value, import_aliases, shadowed, out);
            collect_expr_referenced_names(length, import_aliases, shadowed, out);
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_referenced_names(t, import_aliases, shadowed, out);
            }
            if let Some(b) = base {
                collect_expr_referenced_names(b, import_aliases, shadowed, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_referenced_names(v, import_aliases, shadowed, out);
                }
            }
        }
        ast::ExprKind::Closure { body, .. } => {
            collect_expr_referenced_names(body, import_aliases, shadowed, out)
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_referenced_names(condition, import_aliases, shadowed, out);
            collect_block_referenced_names(then_body, import_aliases, shadowed, out);
            if let Some(eb) = else_body {
                collect_expr_referenced_names(eb, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            collect_cond_referenced_names(condition, import_aliases, shadowed, out);
            collect_block_referenced_names(body, import_aliases, shadowed, out);
        }
        ast::ExprKind::For { iterable, body, .. } => {
            out.push(CalleeRef::AnyMethod("next"));
            out.push(CalleeRef::AnyMethod("close"));
            collect_expr_referenced_names(iterable, import_aliases, shadowed, out);
            collect_block_referenced_names(body, import_aliases, shadowed, out);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_expr_referenced_names(value, import_aliases, shadowed, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_expr_referenced_names(g, import_aliases, shadowed, out);
                }
                collect_expr_referenced_names(&a.body, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::Merge { body, .. }
        | ast::ExprKind::SyncBlock { block: body }
        | ast::ExprKind::SerialBlock { body, .. }
        | ast::ExprKind::Block { block: body, .. }
        | ast::ExprKind::Loop { body, .. }
        | ast::ExprKind::Unsafe(body)
        | ast::ExprKind::MetaBlock { block: body, .. } => {
            collect_block_referenced_names(body, import_aliases, shadowed, out)
        }
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => {
                collect_expr_referenced_names(ex, import_aliases, shadowed, out)
            }
            ast::GoBody::Block(b) => {
                collect_block_referenced_names(b, import_aliases, shadowed, out)
            }
        },
        ast::ExprKind::Select { arms } => {
            for a in arms {
                collect_expr_referenced_names(&a.candidate, import_aliases, shadowed, out);
                collect_expr_referenced_names(&a.handler, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
            if let Some(x) = opt {
                collect_expr_referenced_names(x, import_aliases, shadowed, out);
            }
        }
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn hash_fn_signature(
    h: &mut FingerprintBuilder,
    f: &ast::Function,
    public: bool,
    attrs: &[ast::Attribute],
    src: &str,
    include_body: bool,
    enclosing_type_params: &[&str],
    encl_has_scope_generic: bool,
    susp: &ModuleSuspendSummary,
    priv_callees: &ModulePrivateCallees,
) {
    h.update(b"FN");
    h.update(&[u8::from(public)]);
    hash_attrs(h, attrs, src);
    hash_str(h, &f.name);
    hash_generic_params(h, &f.generics, src);
    let runtime_param_count = f.params.iter().filter(|p| !p.ghost).count();
    h.update(&(runtime_param_count as u64).to_le_bytes());
    for p in f.params.iter().filter(|p| !p.ghost) {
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
    // Conservative transitive suspend bit, `enters_serial` bit, and generic/polymorphic
    // parameter suspend conditions (covers private intra- and cross-module helpers too).
    // Concrete non-generic parameter method calls already fold directly into `may_suspend`
    // and cannot create caller-dependent suspend conditions, so excluding them avoids
    // widening incremental invalidation when editing pure-sync methods.
    let body_has_suspend = susp.may_suspend(f);
    let body_enters_serial = susp.enters_serial(f);
    h.update(&[u8::from(body_has_suspend), u8::from(body_enters_serial)]);
    let mut all_type_params: Vec<&str> = enclosing_type_params.to_vec();
    collect_type_param_names(&f.generics, &mut all_type_params);
    let param_is_poly = |pi: usize| -> bool {
        f.params
            .get(pi)
            .is_some_and(|p| type_ref_can_have_polymorphic_suspend(&p.ty, &all_type_params))
    };
    let inv_params: Vec<usize> = susp
        .invoked_params(f)
        .iter()
        .copied()
        .filter(|&pi| param_is_poly(pi))
        .collect();
    let has_inv_params = !inv_params.is_empty();
    h.update(&(inv_params.len() as u64).to_le_bytes());
    for pi in inv_params {
        h.update(&(pi as u64).to_le_bytes());
    }
    let inv_methods: Vec<(usize, &str)> = susp
        .invoked_param_methods(f)
        .iter()
        .filter(|(pi, _)| param_is_poly(*pi))
        .map(|(pi, mname)| (*pi, mname.as_str()))
        .collect();
    let has_inv_methods = !inv_methods.is_empty();
    h.update(&(inv_methods.len() as u64).to_le_bytes());
    for (pi, mname) in inv_methods {
        h.update(&(pi as u64).to_le_bytes());
        hash_str(h, mname);
    }
    // Fail-closed soundness for `domain_borrow_deps`, `placing_scope_params`, and
    // `task_scope_params` WITHOUT duplicating THIR `domain_borrow_deps.rs`:
    // if an exported function touches scopes, suspends with non-scalar params, or can
    // return a borrowed payload from its params, conservatively hash its own body AND
    // the O(1) SCC digest of all same-module reachable callees so downstream callers
    // always re-run the authoritative THIR + `zil-semantics` + `zil-check` verification.
    let has_scope_effects = encl_has_scope_generic
        || has_scope_generics(&f.generics)
        || f.params
            .iter()
            .filter(|p| !p.ghost)
            .any(|p| type_ref_mentions_scope(&p.ty))
        || f.return_type.as_ref().is_some_and(type_ref_mentions_scope)
        || f.with_contract
            .as_ref()
            .is_some_and(contract_has_scope_clause);
    let has_non_scalar_param = f
        .params
        .iter()
        .filter(|p| !p.ghost)
        .any(|p| !type_ref_is_primitive_scalar(&p.ty));
    let may_pin_across_suspend =
        (body_has_suspend || has_inv_params || has_inv_methods) && has_non_scalar_param;
    let may_return_borrowed_payload = f.return_type.as_ref().is_some_and(|rt| {
        !type_ref_is_primitive_scalar(rt)
            && (type_ref_may_carry_borrow(rt)
                || f.params
                    .iter()
                    .filter(|p| !p.ghost)
                    .any(|p| type_ref_may_carry_borrow(&p.ty)))
    });
    let needs_body_for_effects =
        has_scope_effects || may_pin_across_suspend || may_return_borrowed_payload;
    h.update(&[u8::from(needs_body_for_effects)]);
    if include_body || needs_body_for_effects {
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
    if needs_body_for_effects {
        priv_callees.hash_reachable_callees(f, h);
    }
}

fn fn_has_self_param(f: &ast::Function) -> bool {
    f.params.first().is_some_and(|p| p.name == "self")
}

/// Hashes ONLY the candidate-selection header (name, visibility, and `has_self`) of a
/// private inherent/inline method. Because `infer/call.rs` resolves inherent methods
/// before checking visibility (`E-VISIBILITY`), adding, removing, renaming, or changing
/// visibility / receiver-ness of a private inherent method can shadow a trait method in
/// external callers — while editing ONLY its body preserves external resolution (any
/// transitive suspend/scope effects fold into public callers via `susp`/`priv_callees`).
fn hash_private_method_shadow_header(h: &mut FingerprintBuilder, f: &ast::Function, public: bool) {
    h.update(b"PRIVM");
    hash_str(h, &f.name);
    h.update(&[u8::from(public), u8::from(fn_has_self_param(f))]);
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
    priv_callees: &ModulePrivateCallees,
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
    let runtime_field_count = agg.fields.iter().filter(|f| !f.ghost).count();
    h.update(&(runtime_field_count as u64).to_le_bytes());
    for f in agg.fields.iter().filter(|f| !f.ghost) {
        hash_field(h, f, src);
    }
    let mut encl = Vec::new();
    collect_type_param_names(&agg.generics, &mut encl);
    if !encl.is_empty() {
        encl.push("Self");
    }
    let encl_generic = has_type_or_const_generics(&agg.generics);
    let encl_scope = has_scope_generics(&agg.generics);
    // Include candidate-selection headers for private inline methods (shadowing affects
    // external method lookup -> `E-VISIBILITY`) while keeping their bodies isolated.
    let is_runtime_method = |m: &&ast::Item| {
        !matches!(
            m.kind,
            ast::ItemKind::Meta(
                ast::MetaItem::Formal(_) | ast::MetaItem::Spec { .. } | ast::MetaItem::Proof { .. }
            )
        )
    };
    let runtime_method_count = agg.methods.iter().filter(is_runtime_method).count();
    h.update(&(runtime_method_count as u64).to_le_bytes());
    for m in agg.methods.iter().filter(is_runtime_method) {
        if let ast::ItemKind::Function(f) = &m.kind {
            if !m.public {
                hash_private_method_shadow_header(h, f, m.public);
                continue;
            }
            let inc_body = encl_generic
                || has_type_or_const_generics(&f.generics)
                || fn_is_ct_type_ast(f)
                || fn_has_anon_bound(f)
                || attrs_has_inline(&m.attributes);
            hash_fn_signature(
                h,
                f,
                m.public,
                &m.attributes,
                src,
                inc_body,
                &encl,
                encl_scope,
                susp,
                priv_callees,
            );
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
    priv_callees: &ModulePrivateCallees,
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
    let mut encl = vec!["Self"];
    collect_type_param_names(&tr.generics, &mut encl);
    let encl_scope = has_scope_generics(&tr.generics);
    h.update(&(tr.members.len() as u64).to_le_bytes());
    for m in &tr.members {
        match &m.kind {
            ast::ItemKind::Function(f) => {
                // Default method bodies affect callers/implementors, so include body.
                hash_fn_signature(
                    h,
                    f,
                    m.public,
                    &m.attributes,
                    src,
                    true,
                    &encl,
                    encl_scope,
                    susp,
                    priv_callees,
                );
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

pub(crate) fn hash_impl_entry(
    h: &mut FingerprintBuilder,
    imp: &ast::ImplBlock,
    attrs: &[ast::Attribute],
    src: &str,
    susp: &ModuleSuspendSummary,
    priv_callees: &ModulePrivateCallees,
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
    let mut encl = Vec::new();
    collect_type_param_names(&imp.generics, &mut encl);
    if !encl.is_empty() {
        encl.push("Self");
    }
    let encl_generic = has_type_or_const_generics(&imp.generics);
    let encl_scope = has_scope_generics(&imp.generics)
        || type_ref_mentions_scope(&imp.target)
        || imp.trait_type.as_ref().is_some_and(type_ref_mentions_scope);
    let is_trait_impl = imp.trait_type.is_some();
    // For inherent `impl` blocks, hash candidate-selection headers of private methods
    // (inherent methods shadow trait methods before visibility checks -> `E-VISIBILITY`)
    // while keeping their bodies isolated. For trait `impl` blocks, include all members.
    h.update(&(imp.members.len() as u64).to_le_bytes());
    for m in &imp.members {
        match &m.kind {
            ast::ItemKind::Function(f) => {
                if !is_trait_impl && !m.public {
                    hash_private_method_shadow_header(h, f, m.public);
                    continue;
                }
                let inc_body = encl_generic
                    || has_type_or_const_generics(&f.generics)
                    || fn_is_ct_type_ast(f)
                    || fn_has_anon_bound(f)
                    || attrs_has_inline(&m.attributes);
                hash_fn_signature(
                    h,
                    f,
                    m.public,
                    &m.attributes,
                    src,
                    inc_body,
                    &encl,
                    encl_scope,
                    susp,
                    priv_callees,
                );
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
    let priv_callees = ModulePrivateCallees::build(ast_mod, src);
    module_export_and_decl_fps(logical_path, ast_mod, src, &susp, &priv_callees).0
}

fn module_export_and_decl_fps(
    logical_path: &str,
    ast_mod: &ast::Module,
    src: &str,
    susp: &ModuleSuspendSummary,
    priv_callees: &ModulePrivateCallees,
) -> (Fingerprint, Fingerprint) {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-mod-export-v6\0");
    hash_str(&mut h, logical_path);

    let mut impl_items = Vec::new();
    for (item_idx, item) in ast_mod.items.iter().enumerate() {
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
                    // exports directly; any transitive suspend / scope-effect dependencies
                    // are folded into exported callers via `susp` and `priv_callees`.
                    continue;
                }
                let inc_body = has_type_or_const_generics(&f.generics)
                    || fn_is_ct_type_ast(f)
                    || fn_has_anon_bound(f)
                    || attrs_has_inline(&item.attributes);
                hash_fn_signature(
                    &mut h,
                    f,
                    item.public,
                    &item.attributes,
                    src,
                    inc_body,
                    &[],
                    false,
                    susp,
                    priv_callees,
                );
            }
            ast::ItemKind::Aggregate(agg) => {
                // Hash all aggregates (even private ones may appear in public type aliases or impls).
                hash_aggregate(
                    &mut h,
                    agg,
                    item.public,
                    &item.attributes,
                    src,
                    susp,
                    priv_callees,
                );
            }
            ast::ItemKind::Enum(en) => {
                hash_enum(&mut h, en, item.public, &item.attributes, src);
            }
            ast::ItemKind::Trait(tr) => {
                hash_trait(
                    &mut h,
                    tr,
                    item.public,
                    &item.attributes,
                    src,
                    susp,
                    priv_callees,
                );
            }
            ast::ItemKind::Impl(imp) => {
                impl_items.push((item_idx, item, imp));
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
            ast::ItemKind::Extern {
                abi,
                trusted,
                function,
            } => {
                h.update(b"EXT");
                h.update(&[u8::from(*trusted)]);
                hash_str(&mut h, abi);
                hash_fn_signature(
                    &mut h,
                    function,
                    item.public,
                    &item.attributes,
                    src,
                    false,
                    &[],
                    false,
                    susp,
                    priv_callees,
                );
            }
            ast::ItemKind::Meta(ast::MetaItem::Proof { .. } | ast::MetaItem::Formal(_)) => {
                // Private `#proof` anchors and formal declarations never alter runtime ABI
                // or public runtime export signatures.
            }
            ast::ItemKind::Meta(ast::MetaItem::Spec { name, assume, .. }) => {
                if item.public || *assume {
                    h.update(b"SPEC");
                    h.update(&[u8::from(item.public), u8::from(*assume)]);
                    if let Some(n) = name {
                        hash_str(&mut h, n);
                    }
                    hash_span_slice(&mut h, src, item.span);
                }
            }
            ast::ItemKind::Meta(
                ast::MetaItem::If { .. } | ast::MetaItem::For { .. } | ast::MetaItem::Emit(_),
            ) => {
                h.update(b"META");
                hash_span_slice(&mut h, src, item.span);
            }
        }
    }

    let mut h_decl = h.clone();
    h_decl.update(b"DECL\0");
    let decl_fp = h_decl.digest();

    h.update(b"FULL\0");
    h.update(&(impl_items.len() as u64).to_le_bytes());
    for (item_idx, item, imp) in impl_items {
        h.update(&(item_idx as u64).to_le_bytes());
        hash_impl_entry(&mut h, imp, &item.attributes, src, susp, priv_callees);
    }
    (h.digest(), decl_fp)
}

pub(crate) fn module_has_comptime(ast_mod: &ast::Module) -> bool {
    for item in &ast_mod.items {
        match &item.kind {
            ast::ItemKind::Meta(
                ast::MetaItem::Spec { .. } | ast::MetaItem::Proof { .. } | ast::MetaItem::Formal(_),
            ) => {}
            ast::ItemKind::Meta(
                ast::MetaItem::If { .. } | ast::MetaItem::For { .. } | ast::MetaItem::Emit(_),
            ) => return true,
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
        || block.tail.as_deref().is_some_and(expr_has_comptime)
}

fn stmt_has_comptime(stmt: &ast::Stmt) -> bool {
    match &stmt.kind {
        ast::StmtKind::Binding { value, ty, .. } => {
            ty.as_ref().is_some_and(type_ref_mentions_ct_type) || expr_has_comptime(value)
        }
        ast::StmtKind::Defer(b) => block_has_comptime(b),
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::XorAssign { target, value }
        | ast::StmtKind::CoalesceAssign { target, value } => {
            expr_has_comptime(target) || expr_has_comptime(value)
        }
        ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => {
            expr_has_comptime(e)
        }
        ast::StmtKind::Empty => false,
        ast::StmtKind::Meta(ast::MetaStatement::Formal(_)) => false,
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
        | ast::ChainStep::NumericCast { .. }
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
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => true,
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Continue(_) => false,
        ast::ExprKind::Return(inner) | ast::ExprKind::Break { value: inner, .. } => {
            inner.as_ref().is_some_and(|e| expr_has_comptime(e))
        }
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::NumericCast { expr: inner, .. }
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
        ast::ExprKind::ArrayRepeat { value, length } => {
            expr_has_comptime(value) || expr_has_comptime(length)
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
        } => expr_has_comptime(left) || expr_has_comptime(right),
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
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
        ast::ExprKind::Closure { body, .. } => expr_has_comptime(body),
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            cond_has_comptime(condition)
                || block_has_comptime(then_body)
                || else_body.as_deref().is_some_and(expr_has_comptime)
        }
        ast::ExprKind::While {
            condition, body, ..
        } => cond_has_comptime(condition) || block_has_comptime(body),
        ast::ExprKind::For { iterable, body, .. } => {
            expr_has_comptime(iterable) || block_has_comptime(body)
        }
        ast::ExprKind::Match { value, arms } => {
            expr_has_comptime(value)
                || arms.iter().any(|a| {
                    a.guard.as_ref().is_some_and(expr_has_comptime) || expr_has_comptime(&a.body)
                })
        }
        ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::SerialBlock { body: block, .. }
        | ast::ExprKind::Block { block, .. }
        | ast::ExprKind::Loop { body: block, .. }
        | ast::ExprKind::Unsafe(block) => block_has_comptime(block),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(ex) => expr_has_comptime(ex),
            ast::GoBody::Block(b) => block_has_comptime(b),
        },
        ast::ExprKind::Select { arms } => arms
            .iter()
            .any(|arm| expr_has_comptime(&arm.candidate) || expr_has_comptime(&arm.handler)),
    }
}

// ---------------------------------------------------------------------------
// Transactional Body IR Function Remapper (prev_module -> curr_module)
// ---------------------------------------------------------------------------

pub(crate) struct PrevModuleIndex<'b> {
    prev_module: &'b Module,
    /// `Some(id)` when `name` is unique in `prev_module.functions`; `None` when duplicated/ambiguous.
    prev_fn_by_name: HashMap<&'b str, Option<FnId>>,
    prev_smap_by_fn: HashMap<FnId, &'b FunctionSourceMap>,
    prev_cert_by_fn: HashMap<FnId, &'b FunctionCertificate>,
}

impl<'b> PrevModuleIndex<'b> {
    pub(crate) fn new(
        prev_module: &'b Module,
        prev_source_map: &'b SourceMap,
        prev_cert: Option<&'b Certificate>,
    ) -> Self {
        let mut prev_fn_by_name: HashMap<&'b str, Option<FnId>> =
            HashMap::with_capacity(prev_module.functions.len());
        for (i, f) in prev_module.functions.iter().enumerate() {
            prev_fn_by_name
                .entry(f.name.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(FnId::from_index(i)));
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

    pub(crate) fn has_unique_candidate(&self, fn_name: &str) -> bool {
        let Some(Some(prev_fn_id)) = self.prev_fn_by_name.get(fn_name) else {
            return false;
        };
        self.prev_smap_by_fn.contains_key(prev_fn_id)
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
                            | zil_ir::body::IntrinsicOp::TryJoin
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

/// Transitively closes `seeded_fn_susp` across ALL functions in `module`
/// (including monomorphized generic/closure instances) so a reused function
/// calling a suspending callee directly or through a monomorphized instance
/// always inherits suspension.
pub(crate) fn close_reused_fn_suspends(
    module: &Module,
    root_fn_ids: &[Option<FnId>],
    reused: &[bool],
    seeded_fn_susp: &mut [bool],
) {
    let fn_len = module.functions.len();
    let mut any_susp = false;
    let mut fn_id_susp: Vec<bool> = module
        .functions
        .iter()
        .map(|f| {
            let s = body_contains_suspend(&f.body);
            any_susp |= s;
            s
        })
        .collect();
    for (i, id_opt) in root_fn_ids.iter().enumerate() {
        if seeded_fn_susp.get(i).copied().unwrap_or(false)
            && let Some(id) = *id_opt
            && id.index() < fn_len
        {
            fn_id_susp[id.index()] = true;
            any_susp = true;
        }
    }
    if !any_susp {
        return;
    }
    let mut changed = true;
    while changed {
        changed = false;
        for fid in 0..fn_len {
            if fn_id_susp[fid] {
                continue;
            }
            let body = &module.functions[fid].body;
            let calls_susp = body.blocks.iter().any(|blk| {
                if let Terminator::Call {
                    callee: Callee::Direct(target),
                    ..
                } = &blk.terminator
                {
                    fn_id_susp.get(target.index()).copied().unwrap_or(false)
                } else {
                    false
                }
            });
            if calls_susp {
                fn_id_susp[fid] = true;
                changed = true;
            }
        }
    }
    for (i, id_opt) in root_fn_ids.iter().enumerate() {
        if reused.get(i).copied().unwrap_or(false)
            && let Some(id) = *id_opt
            && fn_id_susp.get(id.index()).copied().unwrap_or(false)
        {
            seeded_fn_susp[i] = true;
        }
    }
}

/// Attempts to reuse `prev_module`'s lowered `Body`, `FunctionSourceMap`, and
/// optional candidate `FunctionCertificate` for root function `curr_fn_id`
/// (canonical name `fn_name`) in `mono`.
///
/// Returns `Some(remapped_cert)` when the body & source map were reused cleanly,
/// or `None` after rolling back cleanly so the caller runs normal `infer_fn` +
/// `Mono::lower_fn`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_reuse_root_fn(
    prev_idx: &PrevModuleIndex<'_>,
    fn_name: &str,
    curr_fn_id: FnId,
    curr_root_by_name: &HashMap<String, Option<FnId>>,
    curr_adt_by_name: &HashMap<String, Option<AdtId>>,
    curr_foreign_by_sym: &HashMap<String, Option<ForeignId>>,
    span_remap: Option<&crate::observed::FnSpanRemap>,
    mono: &mut Mono<'_, '_, '_>,
) -> Option<Option<FunctionCertificate>> {
    let &Some(prev_fn_id) = prev_idx.prev_fn_by_name.get(fn_name)? else {
        return None;
    };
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
        span_remap,
        ty_map: HashMap::new(),
        args_map: HashMap::new(),
        adt_verified: HashMap::new(),
        deferred_ensure_tys: Vec::new(),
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

    // Commit transactional side effects only after signature, body, and source map succeed.
    let deferred = std::mem::take(&mut remapper.deferred_ensure_tys);
    for ty in deferred {
        remapper.mono.ensure_instance_pub(ty);
    }
    remapper.mono.module.functions[curr_fn_id.index()].body = remapped_body;
    remapper.mono.source_map.functions.push(remapped_smap);
    Some(remapped_cert)
}

struct FnRemapper<'m, 'c, 'a, 'e, 'b> {
    prev: &'b Module,
    curr_root_by_name: &'b HashMap<String, Option<FnId>>,
    curr_adt_by_name: &'b HashMap<String, Option<AdtId>>,
    curr_foreign_by_sym: &'b HashMap<String, Option<ForeignId>>,
    span_remap: Option<&'b crate::observed::FnSpanRemap>,
    ty_map: HashMap<TyId, TyId>,
    args_map: HashMap<ArgsId, ArgsId>,
    adt_verified: HashMap<AdtId, AdtId>,
    deferred_ensure_tys: Vec<TyId>,
    mono: &'m mut Mono<'c, 'a, 'e>,
}

impl<'m, 'c, 'a, 'e, 'b> FnRemapper<'m, 'c, 'a, 'e, 'b> {
    #[inline]
    fn remap_span(&self, sp: Span) -> Option<Span> {
        match self.span_remap {
            None => Some(sp),
            Some(sr) => sr.remap_span(sp),
        }
    }

    fn rollback(&mut self, checkpoint_statics: usize, checkpoint_smaps: usize) {
        self.deferred_ensure_tys.clear();
        self.mono.module.statics.truncate(checkpoint_statics);
        self.mono.source_map.functions.truncate(checkpoint_smaps);
    }

    fn remap_adt_id(&mut self, prev_id: AdtId) -> Option<AdtId> {
        if let Some(&mapped) = self.adt_verified.get(&prev_id) {
            return Some(mapped);
        }
        let prev_def: &AdtDef = self.prev.tys.get_adt(prev_id)?;
        let &Some(curr_id) = self.curr_adt_by_name.get(&prev_def.name)? else {
            return None;
        };
        // Tentatively insert before checking fields to handle recursive ADT references cleanly.
        self.adt_verified.insert(prev_id, curr_id);
        let curr_def = self.mono.module.tys.get_adt(curr_id)?.clone();
        if prev_def.kind != curr_def.kind
            || prev_def.type_params != curr_def.type_params
            || prev_def.region_params != curr_def.region_params
            || prev_def.user_drop != curr_def.user_drop
            || prev_def.is_linear != curr_def.is_linear
            || prev_def.not_send != curr_def.not_send
            || prev_def.not_share != curr_def.not_share
            || prev_def.scope_addr != curr_def.scope_addr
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
        let pa = self.prev.tys.get_args(prev_args)?;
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
        let kind = match self.prev.tys.get(prev_ty)? {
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
                    zil_ir::body::OpaqueTy::VecIntoIter { element } => {
                        zil_ir::body::OpaqueTy::VecIntoIter {
                            element: self.remap_ty(*element)?,
                        }
                    }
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
                    | zil_ir::body::OpaqueTy::AsyncTaskGroup
                    | zil_ir::body::OpaqueTy::SerialExec => o.clone(),
                };
                TyKind::Opaque(remapped)
            }
        };
        let curr_ty = self.mono.module.tys.intern(kind);
        self.deferred_ensure_tys.push(curr_ty);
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
        let &Some(curr_id) = self.curr_root_by_name.get(&prev_fn.name)? else {
            return None;
        };
        let remapped_sig = self.remap_fn_sig(&prev_fn.sig)?;
        if remapped_sig != self.mono.module.functions[curr_id.index()].sig {
            return None;
        }
        Some(curr_id)
    }

    fn remap_foreign_id(&mut self, prev_id: ForeignId) -> Option<ForeignId> {
        let prev_f = self.prev.foreigns.get(prev_id.index())?;
        let &Some(curr_id) = self.curr_foreign_by_sym.get(&prev_f.symbol)? else {
            return None;
        };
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
            Operand::Const(c) => {
                // Ensure the constant's primitive type is interned in the new module's
                // TyTable so `zil-check`'s `opspec::operand_ty` lookup always succeeds.
                let ty_kind = match *c {
                    zil_ir::body::ConstValue::Unit => TyKind::Unit,
                    zil_ir::body::ConstValue::Bool(_) => TyKind::Bool,
                    zil_ir::body::ConstValue::Int { ty, .. } => TyKind::Int(ty),
                    zil_ir::body::ConstValue::Float { ty, .. } => TyKind::Float(ty),
                };
                self.mono.module.tys.intern(ty_kind);
                Some(Operand::Const(*c))
            }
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
            Rvalue::Reserve { region, place } => Rvalue::Reserve {
                region: *region,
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
            Rvalue::UnsizeDyn { operand, to } => Rvalue::UnsizeDyn {
                operand: self.remap_operand(operand)?,
                to: self.remap_ty(*to)?,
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
            Rvalue::StaticUtf(sid) => {
                let u8_ty = self
                    .mono
                    .module
                    .tys
                    .intern(TyKind::Int(zil_ir::body::IntTy::U8));
                self.mono.module.tys.intern(TyKind::Slice(u8_ty));
                Rvalue::StaticUtf(self.remap_static_id(*sid)?)
            }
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
                    InstructionKind::SerialEnter { exec, scope } => InstructionKind::SerialEnter {
                        exec: *exec,
                        scope: *scope,
                    },
                    InstructionKind::SerialExit { exec } => {
                        InstructionKind::SerialExit { exec: *exec }
                    }
                    InstructionKind::RegisterDefer { scope, closure } => {
                        InstructionKind::RegisterDefer {
                            scope: *scope,
                            closure: self.remap_operand(closure)?,
                        }
                    }
                };
                instructions.push(Instruction {
                    kind,
                    span: self.remap_span(inst.span)?,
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
                        Callee::Intrinsic(op) => {
                            self.mono.module.tys.intern(TyKind::Unit);
                            self.mono.module.tys.intern(TyKind::Bool);
                            self.mono
                                .module
                                .tys
                                .intern(TyKind::Int(zil_ir::body::IntTy::Usize));
                            self.mono
                                .module
                                .tys
                                .intern(TyKind::Int(zil_ir::body::IntTy::I32));
                            self.mono
                                .module
                                .tys
                                .intern(TyKind::Int(zil_ir::body::IntTy::I64));
                            Callee::Intrinsic(*op)
                        }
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
                terminator_span: self.remap_span(blk.terminator_span)?,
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
        let Some(sr) = self.span_remap else {
            let mut relations = Vec::with_capacity(prev_smap.relations.len());
            for rel in &prev_smap.relations {
                let r = match rel {
                    SourceRelation::Binding { node, local } => SourceRelation::Binding {
                        node: *node,
                        local: *local,
                    },
                    SourceRelation::FieldSelect { node, field, at } => {
                        SourceRelation::FieldSelect {
                            node: *node,
                            field: self.remap_field_ref(*field)?,
                            at: *at,
                        }
                    }
                    SourceRelation::Evaluation { node, ordinal, at } => {
                        SourceRelation::Evaluation {
                            node: *node,
                            ordinal: *ordinal,
                            at: *at,
                        }
                    }
                    SourceRelation::ResourceOp { node, at } => SourceRelation::ResourceOp {
                        node: *node,
                        at: *at,
                    },
                };
                relations.push(r);
            }
            return Some(FunctionSourceMap {
                function: curr_fn_id,
                declaration: prev_smap.declaration,
                relations,
                spans: prev_smap.spans.clone(),
            });
        };

        if prev_smap.declaration != sr.prev_decl_node() {
            return None;
        }
        let declaration = sr.curr_decl_node();
        let curr_decl_start = declaration.0;
        let mut spans = Vec::with_capacity(prev_smap.spans.len());
        let mut span_by_loc: HashMap<OpLocation, Span> =
            HashMap::with_capacity(prev_smap.spans.len());
        for &(at, sp) in &prev_smap.spans {
            let nsp = sr.remap_span(sp)?;
            spans.push((at, nsp));
            span_by_loc.insert(at, nsp);
        }
        let mut relations = Vec::with_capacity(prev_smap.relations.len());
        for rel in &prev_smap.relations {
            let r = match rel {
                SourceRelation::Binding { local, .. } => SourceRelation::Binding {
                    node: NodeId(curr_decl_start.saturating_add(local.index() as u32)),
                    local: *local,
                },
                SourceRelation::FieldSelect { field, at, .. } => {
                    let nsp = span_by_loc.get(at)?;
                    SourceRelation::FieldSelect {
                        node: NodeId(u32::try_from(nsp.start).unwrap_or(u32::MAX)),
                        field: self.remap_field_ref(*field)?,
                        at: *at,
                    }
                }
                SourceRelation::Evaluation { node, ordinal, at } => SourceRelation::Evaluation {
                    node: sr.remap_node_start(*node)?,
                    ordinal: *ordinal,
                    at: *at,
                },
                SourceRelation::ResourceOp { at, .. } => {
                    let nsp = span_by_loc.get(at)?;
                    SourceRelation::ResourceOp {
                        node: NodeId(u32::try_from(nsp.start).unwrap_or(u32::MAX)),
                        at: *at,
                    }
                }
            };
            relations.push(r);
        }
        Some(FunctionSourceMap {
            function: curr_fn_id,
            declaration,
            relations,
            spans,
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
                lin_facts: inv.lin_facts.clone(),
                loan_idx_fresh: inv.loan_idx_fresh.clone(),
                scope_owners,
                ptr_scopes: inv.ptr_scopes.clone(),
                live_scopes: inv.live_scopes.clone(),
                merge_parents: inv.merge_parents.clone(),
            });
        }
        Some(FunctionCertificate {
            function: curr_fn_id,
            invariants,
            arith_certs: prev_cert.arith_certs.clone(),
        })
    }
}

/// Helper used by [`crate::lower_program_incremental`] to pre-populate non-generic
/// root functions and ADTs in `mono` so reused bodies can resolve callees & ADTs.
pub(crate) struct PreRegistered {
    pub(crate) root_fn_ids: Vec<Option<FnId>>,
    pub(crate) root_by_name: HashMap<String, Option<FnId>>,
    pub(crate) adt_by_name: HashMap<String, Option<AdtId>>,
    pub(crate) foreign_by_sym: HashMap<String, Option<ForeignId>>,
    pub(crate) roots: Vec<(String, FnId)>,
}

pub(crate) fn pre_register_non_generic_items(
    mono: &mut Mono<'_, '_, '_>,
    is_ct_type: &[bool],
) -> PreRegistered {
    let mut adt_by_name: HashMap<String, Option<AdtId>> = HashMap::new();
    for i in 0..mono.items.adts.len() {
        let decl = &mono.items.adts[i];
        if decl.generics.is_empty()
            && let Some(id) = mono.adt_id_pub(crate::ty::AdtRef(i as u32), Span::default())
        {
            adt_by_name
                .entry(mono.module.tys.adt(id).name.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(id));
        }
    }
    let mut foreign_by_sym: HashMap<String, Option<ForeignId>> = HashMap::new();
    for (i, f) in mono.module.foreigns.iter().enumerate() {
        foreign_by_sym
            .entry(f.symbol.clone())
            .and_modify(|slot| *slot = None)
            .or_insert(Some(ForeignId(i as u32)));
    }
    let mut root_fn_ids = vec![None; mono.items.fns.len()];
    let mut root_by_name: HashMap<String, Option<FnId>> = HashMap::new();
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
            root_by_name
                .entry(name.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(id));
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
        let src_const_a = "const N: usize = 4;\npub struct Buf { pub data: [i64; N] }\n";
        let src_const_b = "const N: usize = 8;\npub struct Buf { pub data: [i64; N] }\n";
        let m_a = parse_mod(src_const_a);
        let m_b = parse_mod(src_const_b);
        assert_ne!(
            module_export_signature_fp("leaf", &m_a, src_const_a),
            module_export_signature_fp("leaf", &m_b, src_const_b),
            "changing private const N must change export_sig_fp"
        );

        let src_pure_a = "fn deep(x: i64) -> i64 { return x + 1; }\nfn mid(x: i64) -> i64 { return deep(x); }\npub fn api(x: i64) -> i64 { return mid(x); }\n";
        let src_pure_b = "fn deep(x: i64) -> i64 { return x + 2; }\nfn mid(x: i64) -> i64 { return deep(x); }\npub fn api(x: i64) -> i64 { return mid(x); }\n";
        let src_susp = "fn deep(x: i64) -> i64 { yield_now();\n return x + 2; }\nfn mid(x: i64) -> i64 { return deep(x); }\npub fn api(x: i64) -> i64 { return mid(x); }\n";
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
    fn private_helper_changing_generic_suspend_conditions_changes_export_and_dep_fp() {
        // 1. Generic CallableParam forwarding through a private helper (`app -> mid -> lib`):
        let lib_v1 = r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return x;
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
"#;
        let lib_v1_pure = r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return x + 1;
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
"#;
        let lib_v2_invokes_cb = r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
"#;
        let mid_src = r#"
import lib;
pub fn wrap<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return lib.run(cb, x);
}
"#;
        let app_src = r#"
import mid;
fn main() -> i32 {
    return 0;
}
"#;
        let ast_mid = parse_mod(mid_src);
        let ast_app = parse_mod(app_src);
        let file_ids = [0u32, 1, 2];
        let import_edges = vec![vec![1usize], vec![2usize], vec![]];

        let run_records = |lib_src: &str| {
            let ast_lib = parse_mod(lib_src);
            let inputs = vec![
                ModuleInput {
                    path: "app".into(),
                    ast: &ast_app,
                },
                ModuleInput {
                    path: "mid".into(),
                    ast: &ast_mid,
                },
                ModuleInput {
                    path: "lib".into(),
                    ast: &ast_lib,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(app_src.as_bytes()),
                Fingerprint::of(mid_src.as_bytes()),
                Fingerprint::of(lib_src.as_bytes()),
            ];
            let texts = [app_src, mid_src, lib_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let rec_v1 = run_records(lib_v1);
        let rec_v1_pure = run_records(lib_v1_pure);
        let rec_v2 = run_records(lib_v2_invokes_cb);

        assert_eq!(
            rec_v1[2].export_sig_fp, rec_v1_pure[2].export_sig_fp,
            "pure private generic helper edit must preserve lib export_sig_fp"
        );
        assert_eq!(
            rec_v1[0].dep_iface_fp, rec_v1_pure[0].dep_iface_fp,
            "pure private generic helper edit must preserve app dep_iface_fp"
        );
        assert_ne!(
            rec_v1[2].export_sig_fp, rec_v2[2].export_sig_fp,
            "private helper starting to invoke generic callback must change lib export_sig_fp"
        );
        assert_ne!(
            rec_v1[1].export_sig_fp, rec_v2[1].export_sig_fp,
            "transitive wrapper mid must observe changed generic callback suspend condition"
        );
        assert_ne!(
            rec_v1[0].dep_iface_fp, rec_v2[0].dep_iface_fp,
            "downstream app dep_iface_fp must change when private helper adds callback call"
        );

        // 2. Generic TraitMethod forwarding through a private helper (`app -> mid -> lib`):
        let t_lib_v1 = r#"
pub trait Puller {
    fn pull(self~) -> i64;
    fn peek(self~) -> i64 with sync;
}
fn priv_drive<S: Puller>(s: S~) -> i64 {
    return s.peek();
}
pub fn drive<S: Puller>(s: S~) -> i64 {
    return priv_drive(s);
}
"#;
        let t_lib_v2 = r#"
pub trait Puller {
    fn pull(self~) -> i64;
    fn peek(self~) -> i64 with sync;
}
fn priv_drive<S: Puller>(s: S~) -> i64 {
    return s.pull();
}
pub fn drive<S: Puller>(s: S~) -> i64 {
    return priv_drive(s);
}
"#;
        let t_mid_src = r#"
import lib;
pub fn forward_drive<S: lib.Puller>(s: S~) -> i64 {
    return lib.drive(s);
}
"#;
        let ast_t_mid = parse_mod(t_mid_src);
        let run_trait_records = |lib_src: &str| {
            let ast_lib = parse_mod(lib_src);
            let inputs = vec![
                ModuleInput {
                    path: "app".into(),
                    ast: &ast_app,
                },
                ModuleInput {
                    path: "mid".into(),
                    ast: &ast_t_mid,
                },
                ModuleInput {
                    path: "lib".into(),
                    ast: &ast_lib,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(app_src.as_bytes()),
                Fingerprint::of(t_mid_src.as_bytes()),
                Fingerprint::of(lib_src.as_bytes()),
            ];
            let texts = [app_src, t_mid_src, lib_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };
        let trec_v1 = run_trait_records(t_lib_v1);
        let trec_v2 = run_trait_records(t_lib_v2);
        assert_ne!(
            trec_v1[2].export_sig_fp, trec_v2[2].export_sig_fp,
            "private helper switching trait method from sync peek() to pull() must change lib export_sig_fp"
        );
        assert_ne!(
            trec_v1[0].dep_iface_fp, trec_v2[0].dep_iface_fp,
            "downstream app dep_iface_fp must change when private helper switches trait method"
        );
    }

    #[test]
    fn tarjan_scc_dep_records_handles_deep_chain_and_cycles_linearly() {
        let n = 5_000usize;
        let base_src = "pub fn f(x: i64) -> i64 { return x + 1; }\n";
        let edited_sig_src = "pub fn f(x: i64, y: i64) -> i64 { return x + y; }\n";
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

    #[test]
    fn concrete_sync_method_call_edit_preserves_export_and_global_coherence_fp() {
        let lib_v1 = r#"
pub struct Counter {
    n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_a();
    }
}
pub fn run_counter(c: Counter~) -> i64 {
    return c.step_a();
}
"#;
        let lib_v1_other_sync_method = r#"
pub struct Counter {
    n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_b();
    }
}
pub fn run_counter(c: Counter~) -> i64 {
    return c.step_b();
}
"#;
        let lib_v2_suspends = r#"
pub struct Counter {
    n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        yield_now();
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_b();
    }
}
pub fn run_counter(c: Counter~) -> i64 {
    return c.step_b();
}
"#;
        let app_src = "import lib;\nfn main() -> i32 { return 0; }\n";
        let peer_src = "pub fn unrelated(x: i64) -> i64 { return x + 1; }\n";
        let ast_app = parse_mod(app_src);
        let ast_peer = parse_mod(peer_src);
        let file_ids = [0u32, 1, 2];
        let import_edges = vec![vec![2usize], vec![], vec![]];

        let run = |lib_src: &str| {
            let ast_lib = parse_mod(lib_src);
            let inputs = vec![
                ModuleInput {
                    path: "app".into(),
                    ast: &ast_app,
                },
                ModuleInput {
                    path: "peer".into(),
                    ast: &ast_peer,
                },
                ModuleInput {
                    path: "lib".into(),
                    ast: &ast_lib,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(app_src.as_bytes()),
                Fingerprint::of(peer_src.as_bytes()),
                Fingerprint::of(lib_src.as_bytes()),
            ];
            let texts = [app_src, peer_src, lib_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r1 = run(lib_v1);
        let r1_sync_edit = run(lib_v1_other_sync_method);
        let r2_susp = run(lib_v2_suspends);

        assert_eq!(
            r1[2].export_sig_fp, r1_sync_edit[2].export_sig_fp,
            "switching between concrete sync method calls must preserve lib export_sig_fp"
        );
        assert_eq!(
            r1[0].dep_iface_fp, r1_sync_edit[0].dep_iface_fp,
            "switching between concrete sync method calls must preserve downstream app dep_iface_fp"
        );
        assert_eq!(
            r1[1].dep_iface_fp, r1_sync_edit[1].dep_iface_fp,
            "switching between concrete sync impl methods must preserve unrelated peer dep_iface_fp (global_coherence_fp)"
        );
        assert_ne!(
            r1[2].export_sig_fp, r2_susp[2].export_sig_fp,
            "sync-to-suspend concrete method edit must invalidate lib export_sig_fp"
        );
        assert_ne!(
            r1[0].dep_iface_fp, r2_susp[0].dep_iface_fp,
            "sync-to-suspend concrete method edit must invalidate downstream app dep_iface_fp"
        );
    }

    #[test]
    fn per_trait_and_per_type_coherence_isolates_unrelated_impls_and_invalidates_used_ones() {
        let core_base = r#"
pub trait UsedTrait {
    fn used_val(self^) -> i64 with sync;
}
pub trait UnrelatedTrait {
    fn other_val(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
}
pub struct UnrelatedType {
    pub y: i64,
}
impl UsedTrait for Target {
    fn used_val(self^) -> i64 with sync {
        return self.x + 1;
    }
}
pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#;
        let core_add_unrelated_impl = format!(
            "{core_base}\n\
impl UnrelatedTrait for UnrelatedType {{\n\
    fn other_val(self^) -> i64 with sync {{ return self.y * 3; }}\n\
}}\n\
impl UnrelatedType {{\n\
    pub fn bonus(self^) -> i64 {{ return self.y + 7; }}\n\
}}\n"
        );
        let core_add_unrelated_blanket = format!(
            "{core_base}\n\
impl<U> UnrelatedTrait for U {{\n\
    fn other_val(self^) -> i64 with sync {{ return 99; }}\n\
}}\n"
        );
        let core_remove_used_impl = r#"
pub trait UsedTrait {
    fn used_val(self^) -> i64 with sync;
}
pub trait UnrelatedTrait {
    fn other_val(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
}
pub struct UnrelatedType {
    pub y: i64,
}
pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#;
        let core_add_used_blanket = format!(
            "{core_remove_used_impl}\n\
impl<U> UsedTrait for U {{\n\
    fn used_val(self^) -> i64 with sync {{ return 42; }}\n\
}}\n"
        );
        // Consumer B imports `core` and calls `make_target` + `.used_val()` (never naming `Target` or `UsedTrait`!).
        let consumer_src = r#"
import core;
pub fn compute(x: i64) -> i64 {
    let t = core.make_target(x);
    return t.used_val();
}
"#;
        // Peer C does not even import `core`.
        let peer_src = "pub fn pure_peer(x: i64) -> i64 { return x + 10; }\n";
        let ast_consumer = parse_mod(consumer_src);
        let ast_peer = parse_mod(peer_src);
        let file_ids = [0u32, 1, 2];
        let import_edges = vec![vec![2usize], vec![], vec![]];

        let run = |core_src: &str| {
            let ast_core = parse_mod(core_src);
            let inputs = vec![
                ModuleInput {
                    path: "consumer".into(),
                    ast: &ast_consumer,
                },
                ModuleInput {
                    path: "peer".into(),
                    ast: &ast_peer,
                },
                ModuleInput {
                    path: "core".into(),
                    ast: &ast_core,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(consumer_src.as_bytes()),
                Fingerprint::of(peer_src.as_bytes()),
                Fingerprint::of(core_src.as_bytes()),
            ];
            let texts = [consumer_src, peer_src, core_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r_base = run(core_base);
        let r_unrel = run(&core_add_unrelated_impl);
        let r_unrel_blanket = run(&core_add_unrelated_blanket);
        let r_rm_used = run(core_remove_used_impl);
        let r_used_blanket = run(&core_add_used_blanket);

        assert_eq!(
            r_base[0].dep_iface_fp, r_unrel[0].dep_iface_fp,
            "adding unrelated trait/inherent impl in imported core must preserve consumer dep_iface_fp"
        );
        assert_eq!(
            r_base[1].dep_iface_fp, r_unrel[1].dep_iface_fp,
            "adding unrelated trait/inherent impl must preserve unrelated peer dep_iface_fp"
        );
        assert_eq!(
            r_base[0].dep_iface_fp, r_unrel_blanket[0].dep_iface_fp,
            "adding unrelated blanket impl (distinct trait & method name) must preserve consumer dep_iface_fp"
        );
        assert_ne!(
            r_base[0].dep_iface_fp, r_rm_used[0].dep_iface_fp,
            "removing UsedTrait impl for Target must invalidate consumer dep_iface_fp"
        );
        assert_eq!(
            r_base[1].dep_iface_fp, r_rm_used[1].dep_iface_fp,
            "removing UsedTrait impl for Target must NOT invalidate unrelated peer"
        );
        assert_ne!(
            r_rm_used[0].dep_iface_fp, r_used_blanket[0].dep_iface_fp,
            "adding blanket impl for UsedTrait must invalidate consumer dep_iface_fp"
        );
    }

    #[test]
    fn domain_borrow_deps_and_enters_serial_invalidate_without_signature_change() {
        let lib_safe_v1 = r#"
pub struct State {
    pub count: i64,
}
fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}
pub fn pure_api(x: i64) -> i64 {
    return unrelated_priv(x);
}
fn pause() -> i64 {
    yield_now();
    return 10;
}
fn priv_touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count;
    return pause() + v;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    return priv_touch(s);
}
"#;
        // Editing an unrelated private helper reachable only from pure non-scoped `pure_api`
        // must STILL preserve `export_sig_fp` and downstream `dep_iface_fp`!
        let lib_unrelated_priv_edit = r#"
pub struct State {
    pub count: i64,
}
fn unrelated_priv(x: i64) -> i64 {
    return x * 3 + 7;
}
pub fn pure_api(x: i64) -> i64 {
    return unrelated_priv(x);
}
fn pause() -> i64 {
    yield_now();
    return 10;
}
fn priv_touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count;
    return pause() + v;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    return priv_touch(s);
}
"#;
        // GPT-6 counterexample: `let r = s.count^; return pause() + r.*` inside a private helper
        // (left operand `pause()` suspends while `r` is live across the call for the right operand).
        let lib_unsafe_expr_borrow_across_call = r#"
pub struct State {
    pub count: i64,
}
fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}
pub fn pure_api(x: i64) -> i64 {
    return unrelated_priv(x);
}
fn pause() -> i64 {
    yield_now();
    return 10;
}
fn priv_touch<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    return pause() + r.*;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    return priv_touch(s);
}
"#;
        let lib_unsafe_borrow_across_yield = r#"
pub struct State {
    pub count: i64,
}
fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}
pub fn pure_api(x: i64) -> i64 {
    return unrelated_priv(x);
}
fn pause() -> i64 {
    yield_now();
    return 10;
}
fn priv_touch<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    yield_now();
    return r.*;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    return priv_touch(s);
}
"#;
        let lib_enters_serial = r#"
pub struct State {
    pub count: i64,
}
fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}
pub fn pure_api(x: i64) -> i64 {
    return unrelated_priv(x);
}
fn pause() -> i64 {
    yield_now();
    return 10;
}
fn priv_touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count + 1;
    serial @w {
        yield_now()
    }
    return v;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    return priv_touch(s);
}
"#;
        let caller_src = r#"
import lib;
pub fn run<@w>(s: lib.State@w) -> i64 with @w^ {
    return lib.touch(s);
}
"#;
        let ast_caller = parse_mod(caller_src);
        let file_ids = [0u32, 1];
        let import_edges = vec![vec![1usize], vec![]];

        let run = |lib_src: &str| {
            let ast_lib = parse_mod(lib_src);
            let inputs = vec![
                ModuleInput {
                    path: "caller".into(),
                    ast: &ast_caller,
                },
                ModuleInput {
                    path: "lib".into(),
                    ast: &ast_lib,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(caller_src.as_bytes()),
                Fingerprint::of(lib_src.as_bytes()),
            ];
            let texts = [caller_src, lib_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r_v1 = run(lib_safe_v1);
        let r_unrel = run(lib_unrelated_priv_edit);
        let r_expr_borrow = run(lib_unsafe_expr_borrow_across_call);
        let r_borrow = run(lib_unsafe_borrow_across_yield);
        let r_serial = run(lib_enters_serial);

        assert_eq!(
            r_v1[1].export_sig_fp, r_unrel[1].export_sig_fp,
            "editing unrelated private helper must preserve export_sig_fp"
        );
        assert_eq!(
            r_v1[0].dep_iface_fp, r_unrel[0].dep_iface_fp,
            "editing unrelated private helper must preserve caller dep_iface_fp"
        );
        assert_ne!(
            r_v1[1].export_sig_fp, r_expr_borrow[1].export_sig_fp,
            "holding domain borrow across `return pause() + r.*` via private helper must invalidate export_sig_fp"
        );
        assert_ne!(
            r_v1[0].dep_iface_fp, r_expr_borrow[0].dep_iface_fp,
            "holding domain borrow across `return pause() + r.*` via private helper must invalidate downstream caller dep_iface_fp"
        );
        assert_ne!(
            r_v1[1].export_sig_fp, r_borrow[1].export_sig_fp,
            "holding domain borrow across yield_now must invalidate export_sig_fp even when may_suspend was already true"
        );
        assert_ne!(
            r_v1[0].dep_iface_fp, r_borrow[0].dep_iface_fp,
            "holding domain borrow across yield_now must invalidate downstream caller dep_iface_fp"
        );
        assert_ne!(
            r_v1[1].export_sig_fp, r_serial[1].export_sig_fp,
            "entering serial @w inside body must invalidate export_sig_fp"
        );
        assert_ne!(
            r_v1[0].dep_iface_fp, r_serial[0].dep_iface_fp,
            "entering serial @w inside body must invalidate downstream caller dep_iface_fp"
        );
    }

    #[test]
    fn deeply_nested_20_loops_suspending_fn_hashes_linearly() {
        // Regression test: 20-deep nested `while` / `loop` blocks inside a suspending
        // function MUST be fingerprinted in strictly linear O(AST) time (never 2^20).
        let mut src = String::from(
            "pub struct State { pub count: i64 }\n\
             pub fn deep<@w>(s: State@w, n: i64) -> i64 with @w^ {\n\
                 var acc: i64 = s.count;\n",
        );
        for d in 0..20 {
            if d % 2 == 0 {
                src.push_str(&format!("while n > {d} {{\n"));
            } else {
                src.push_str("loop {\n");
            }
        }
        src.push_str("yield_now();\nacc += 1;\nbreak;\n");
        for _ in 0..20 {
            src.push_str("break;\n}\n");
        }
        src.push_str("return acc;\n}\n");

        let ast_mod = parse_mod(&src);
        let inputs = [ModuleInput {
            path: "deep".into(),
            ast: &ast_mod,
        }];
        let file_ids = [0u32];
        let text_fps = [Fingerprint::of(src.as_bytes())];
        let texts = [src.as_str()];
        let import_edges = [Vec::new()];

        let t0 = std::time::Instant::now();
        let recs = compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges);
        let elapsed = t0.elapsed();
        assert_eq!(recs.len(), 1);
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "20-deep nested loop suspending fn must hash linearly (< 1s), took {elapsed:?}"
        );
    }

    #[test]
    fn builtin_type_self_referential_impl_terminates_and_tracks_coherence() {
        // Regression test: `impl` on builtin types (`str`, `i64`, `Vec<T>`) whose method
        // signatures reference the same or mutually-recursive builtin types must terminate
        // immediately in `CoherenceIndex` BFS while still invalidating consumers of that
        // builtin trait/method and isolating unrelated consumers.
        let std_like_v1 = r#"
pub trait StrExt {
    fn tag_str(self, other: str) -> str with sync;
}
impl StrExt for str {
    fn tag_str(self, other: str) -> str with sync {
        return self;
    }
}
impl i64 {
    pub fn pair_sum(self, other: i64) -> i64 {
        return self + other;
    }
}
"#;
        let std_like_v2 = r#"
pub trait StrExt {
    fn tag_str(self, other: str) -> str with sync;
}
impl i64 {
    pub fn pair_sum(self, other: i64) -> i64 {
        return self + other;
    }
}
"#;
        let str_caller = r#"
import ext;
pub fn use_str(s: str) -> str {
    return s.tag_str("hi");
}
"#;
        let bool_peer = r#"
pub fn flip(b: bool) -> bool {
    return !b;
}
"#;
        let ast_caller = parse_mod(str_caller);
        let ast_peer = parse_mod(bool_peer);
        let file_ids = [0u32, 1, 2];
        let import_edges = vec![vec![2usize], vec![], vec![]];

        let run = |ext_src: &str| {
            let ast_ext = parse_mod(ext_src);
            let inputs = vec![
                ModuleInput {
                    path: "caller".into(),
                    ast: &ast_caller,
                },
                ModuleInput {
                    path: "peer".into(),
                    ast: &ast_peer,
                },
                ModuleInput {
                    path: "ext".into(),
                    ast: &ast_ext,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(str_caller.as_bytes()),
                Fingerprint::of(bool_peer.as_bytes()),
                Fingerprint::of(ext_src.as_bytes()),
            ];
            let texts = [str_caller, bool_peer, ext_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r1 = run(std_like_v1);
        let r2 = run(std_like_v2);
        assert_ne!(
            r1[0].dep_iface_fp, r2[0].dep_iface_fp,
            "removing impl StrExt for str must invalidate str_caller"
        );
        assert_eq!(
            r1[1].dep_iface_fp, r2[1].dep_iface_fp,
            "removing impl StrExt for str must NOT invalidate unrelated bool_peer"
        );
    }

    #[test]
    fn private_method_shadowing_invalidates_while_private_method_body_edit_reuses() {
        let core_base = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
    fn existing_priv(self^) -> i64 {
        return self.x + 1;
    }
}
impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
}
impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}
pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;
        // Positive control: editing ONLY the body of existing non-shadowing private inline &
        // private inherent impl methods must preserve downstream `dep_iface_fp`.
        let core_priv_body_edit = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
    fn existing_priv(self^) -> i64 {
        return self.x * 10 + 3;
    }
}
impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x * 20 + 4;
    }
}
impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}
pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;
        // Shadowing via inline private method `fn tag(self^)` inside `struct Target`
        let core_add_inline_shadow = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
    fn existing_priv(self^) -> i64 {
        return self.x + 1;
    }
    fn tag(self^) -> i64 {
        return 99;
    }
}
impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
}
impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}
pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;
        // Shadowing via separate inherent `impl Target` private method `fn tag(self^)`
        let core_add_impl_shadow = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub struct Target {
    pub x: i64,
    fn existing_priv(self^) -> i64 {
        return self.x + 1;
    }
}
impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
    fn tag(self^) -> i64 {
        return 99;
    }
}
impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}
pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;
        let consumer_src = r#"
import core;
pub fn read(v: i64) -> i64 {
    let t = core.make_target(v);
    return t.tag();
}
"#;
        let ast_consumer = parse_mod(consumer_src);
        let file_ids = [0u32, 1];
        let import_edges = vec![vec![1usize], vec![]];

        let run = |core_src: &str| {
            let ast_core = parse_mod(core_src);
            let inputs = vec![
                ModuleInput {
                    path: "consumer".into(),
                    ast: &ast_consumer,
                },
                ModuleInput {
                    path: "core".into(),
                    ast: &ast_core,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(consumer_src.as_bytes()),
                Fingerprint::of(core_src.as_bytes()),
            ];
            let texts = [consumer_src, core_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r_base = run(core_base);
        let r_body = run(core_priv_body_edit);
        let r_inline = run(core_add_inline_shadow);
        let r_impl = run(core_add_impl_shadow);

        assert_eq!(
            r_base[0].dep_iface_fp, r_body[0].dep_iface_fp,
            "editing bodies of existing non-shadowing private methods must preserve consumer dep_iface_fp"
        );
        assert_ne!(
            r_base[0].dep_iface_fp, r_inline[0].dep_iface_fp,
            "adding private inline method `tag` on Target must invalidate consumer dep_iface_fp"
        );
        assert_ne!(
            r_base[0].dep_iface_fp, r_impl[0].dep_iface_fp,
            "adding private inherent impl method `tag` on Target must invalidate consumer dep_iface_fp"
        );
    }

    #[test]
    fn explicit_numeric_literal_suffix_u8_tracks_builtin_coherence() {
        let core_v1 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 11;
    }
}
"#;
        let core_add_unrelated_u16 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 11;
    }
}
impl Show for u16 {
    fn tag(self^) -> i64 with sync {
        return 22;
    }
}
"#;
        let core_remove_u8 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
"#;
        // Consumer never names `u8` or `Show` — ONLY uses the suffixed literal `7u8` and `.tag()`.
        let consumer_src = r#"
import core;
pub fn read_u8() -> i64 {
    let x = 7u8;
    return x.tag();
}
"#;
        let ast_consumer = parse_mod(consumer_src);
        let file_ids = [0u32, 1];
        let import_edges = vec![vec![1usize], vec![]];

        let run = |core_src: &str| {
            let ast_core = parse_mod(core_src);
            let inputs = vec![
                ModuleInput {
                    path: "consumer".into(),
                    ast: &ast_consumer,
                },
                ModuleInput {
                    path: "core".into(),
                    ast: &ast_core,
                },
            ];
            let text_fps = vec![
                Fingerprint::of(consumer_src.as_bytes()),
                Fingerprint::of(core_src.as_bytes()),
            ];
            let texts = [consumer_src, core_src];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let r_v1 = run(core_v1);
        let r_u16 = run(core_add_unrelated_u16);
        let r_rm = run(core_remove_u8);

        assert_ne!(
            r_v1[0].dep_iface_fp, r_rm[0].dep_iface_fp,
            "removing `impl Show for u8` must invalidate consumer that only wrote `7u8`"
        );
        // Note: `consumer` references `Show` via `u8 -> Show::tag`, so `impl Show for u16`
        // lands in `trait_buckets[Show]` (sound!). Check an unrelated trait on `u16` hits cache:
        let core_add_unrelated_trait_u16 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub trait Other {
    fn other(self^) -> i64 with sync;
}
impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 11;
    }
}
impl Other for u16 {
    fn other(self^) -> i64 with sync {
        return 33;
    }
}
"#;
        let core_base_with_other = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}
pub trait Other {
    fn other(self^) -> i64 with sync;
}
impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 11;
    }
}
"#;
        let r_other_base = run(core_base_with_other);
        let r_other_u16 = run(core_add_unrelated_trait_u16);
        assert_eq!(
            r_other_base[0].dep_iface_fp, r_other_u16[0].dep_iface_fp,
            "adding `impl Other for u16` must NOT invalidate consumer that only wrote `7u8`"
        );
        let _ = r_u16;
    }

    #[test]
    fn five_hundred_chained_scope_generic_fns_hash_linearly_and_track_tail_edits() {
        // Regression test for P2: 500 chained scope-generic public functions `f_0 -> f_1 -> ... -> f_499`
        // must be fingerprinted in strictly O(AST + V + E) time (via Tarjan SCC + 32-byte memoized
        // digests, never O(N^2) body re-hashing) AND editing `f_499` must invalidate `f_0`.
        let make_chain = |tail_delta: i64, unrelated_delta: i64| -> String {
            let mut src = format!(
                "pub struct State {{ pub count: i64 }}\n\
                 fn unrelated_priv(x: i64) -> i64 {{ return x + {unrelated_delta}; }}\n\
                 pub fn unrelated_api(x: i64) -> i64 {{ return unrelated_priv(x); }}\n"
            );
            for i in 0..499 {
                src.push_str(&format!(
                    "pub fn f_{i}<@w>(s: State@w) -> i64 with @w^ {{ return f_{}(s); }}\n",
                    i + 1
                ));
            }
            src.push_str(&format!(
                "pub fn f_499<@w>(s: State@w) -> i64 with @w^ {{ return s.count + {tail_delta}; }}\n"
            ));
            src
        };

        let src_v1 = make_chain(1, 10);
        let src_v1_unrel = make_chain(1, 20);
        let src_v2_tail = make_chain(2, 10);

        let ast_v1 = parse_mod(&src_v1);
        let ast_v1_unrel = parse_mod(&src_v1_unrel);
        let ast_v2_tail = parse_mod(&src_v2_tail);

        let hash_one = |ast_mod: &ast::Module, src: &str| {
            let inputs = [ModuleInput {
                path: "chain".into(),
                ast: ast_mod,
            }];
            let file_ids = [0u32];
            let text_fps = [Fingerprint::of(src.as_bytes())];
            let texts = [src];
            let import_edges = [Vec::new()];
            compute_module_dep_records(&inputs, &file_ids, &text_fps, &texts, &import_edges)
        };

        let t0 = std::time::Instant::now();
        let r_v1 = hash_one(&ast_v1, &src_v1);
        let elapsed = t0.elapsed();
        let r_unrel = hash_one(&ast_v1_unrel, &src_v1_unrel);
        let r_tail = hash_one(&ast_v2_tail, &src_v2_tail);

        eprintln!(
            "[G10.9 P2] 500-fn scope-generic chain compute_module_dep_records: {:.2} ms",
            elapsed.as_secs_f64() * 1000.0
        );
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "500-fn scope-generic chain must hash linearly (< 500ms), took {elapsed:?}"
        );
        assert_eq!(
            r_v1[0].export_sig_fp, r_unrel[0].export_sig_fp,
            "editing unrelated private fn must preserve chain export_sig_fp"
        );
        assert_ne!(
            r_v1[0].export_sig_fp, r_tail[0].export_sig_fp,
            "editing tail `f_499` body must invalidate chain export_sig_fp"
        );

        // Also directly check that `f_0`'s own SCC digest in `ModulePrivateCallees` changed when `f_499` changed!
        let ast::ItemKind::Function(f0_v1) = &ast_v1.items[3].kind else {
            panic!("expected f_0 function item");
        };
        let ast::ItemKind::Function(f0_v2) = &ast_v2_tail.items[3].kind else {
            panic!("expected f_0 function item");
        };
        let pc_v1 = ModulePrivateCallees::build(&ast_v1, &src_v1);
        let pc_v2 = ModulePrivateCallees::build(&ast_v2_tail, &src_v2_tail);
        let mut h1 = FingerprintBuilder::new();
        let mut h2 = FingerprintBuilder::new();
        pc_v1.hash_reachable_callees(f0_v1, &mut h1);
        pc_v2.hash_reachable_callees(f0_v2, &mut h2);
        assert_ne!(
            h1.digest(),
            h2.digest(),
            "editing `f_499` body must transitively change `f_0`'s memoized SCC callee digest"
        );
    }

    #[test]
    fn prev_module_index_marks_duplicate_function_names_ambiguous() {
        let mut m = Module::default();
        let unit_ty = m.tys.intern(TyKind::Unit);
        let mk_fn = |name: &str| Function {
            name: name.to_string(),
            sig: FnSig {
                params: Vec::new(),
                result: unit_ty,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: zil_ir::body::ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 0,
                locals: Vec::new(),
                captures: Vec::new(),
                closure: None,
                result: unit_ty,
                param_env: zil_ir::body::ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: Vec::new(),
            },
        };
        m.functions.push(mk_fn("unique_fn"));
        m.functions.push(mk_fn("dup_fn"));
        m.functions.push(mk_fn("dup_fn"));

        let mut sm = SourceMap::default();
        for i in 0..3 {
            sm.functions.push(FunctionSourceMap {
                function: FnId::from_index(i),
                declaration: zil_base::NodeId(i as u32),
                relations: Vec::new(),
                spans: Vec::new(),
            });
        }

        let idx = PrevModuleIndex::new(&m, &sm, None);
        assert!(
            idx.has_unique_candidate("unique_fn"),
            "unique function with source map must be eligible"
        );
        assert!(
            !idx.has_unique_candidate("dup_fn"),
            "duplicate function names must be conservatively marked ambiguous"
        );
        assert!(!idx.has_unique_candidate("missing_fn"));
    }

    #[test]
    fn incremental_lowering_lazily_reinfers_reused_root_for_dyn_slot_and_opaque_return() {
        let lib_src = r#"
pub trait Render {
    fn score(self^) -> i64 with sync;
}

pub struct Card {
    pub value: i64,
}

impl Render for Card {
    fn score(self^) -> i64 with sync {
        return self.value * 2;
    }
}

pub fn make_card(v: i64) -> Card {
    return Card { value: v };
}

pub fn hidden_card(v: i64) -> #Render {
    return Card { value: v + 1 };
}
"#;
        let app_v1 = r#"
import lib;
fn main() -> i32 {
    let c = lib.make_card(10);
    let r: dyn lib.Render^ = c^;
    let h = lib.hidden_card(5);
    return i32(r.score() + h.score());
}
"#;
        let app_v2 = r#"
import lib;
fn main() -> i32 {
    let c = lib.make_card(20);
    let r: dyn lib.Render^ = c^;
    let h = lib.hidden_card(7);
    return i32(r.score() + h.score());
}
"#;
        let lib_ast = parse_mod(lib_src);
        let app1_ast = parse_mod(app_v1);
        let app2_ast = parse_mod(app_v2);

        let cold = crate::lower_program(
            &[
                ModuleInput {
                    path: "lib".into(),
                    ast: &lib_ast,
                },
                ModuleInput {
                    path: "main".into(),
                    ast: &app1_ast,
                },
            ],
            crate::Limits::default(),
            None,
        )
        .expect("cold lower");

        let reusable: std::collections::HashSet<usize> = std::collections::HashSet::from([0usize]);
        let inc = crate::lower_program_incremental(
            &[
                ModuleInput {
                    path: "lib".into(),
                    ast: &lib_ast,
                },
                ModuleInput {
                    path: "main".into(),
                    ast: &app2_ast,
                },
            ],
            crate::Limits::default(),
            None,
            Some(IncrementalBaseline {
                prev_module: &cold.module,
                prev_source_map: &cold.source_map,
                prev_cert: None,
                reusable_modules: &reusable,
            }),
        )
        .expect("incremental lower with dyn slot + opaque return");

        assert!(
            inc.incremental_stats.committed_roots >= 2,
            "expected clean lib roots to commit via remapping: {:?}",
            inc.incremental_stats
        );
        assert!(
            inc.incremental_stats.reinferred_roots >= 1,
            "expected demand-driven THIR recovery for dyn slot method on reused root: {:?}",
            inc.incremental_stats
        );
        assert_eq!(
            inc.incremental_stats.missing_maps, 0,
            "no queued instance may lack a source map: {:?}",
            inc.incremental_stats
        );
        assert_eq!(
            inc.module.functions.len(),
            inc.source_map.functions.len(),
            "every emitted function must have a corresponding source map entry"
        );
    }

    #[test]
    fn fn_remapper_rejects_adt_flag_mismatch_duplicates_and_oob_ids() {
        let base_src = r#"
pub struct Item {
    pub x: i64,
}
pub fn touch(v: Item) -> i64 {
    return v.x + 1;
}
"#;
        let base_ast = parse_mod(base_src);
        let lowered = crate::lower_program(
            &[ModuleInput {
                path: "m".into(),
                ast: &base_ast,
            }],
            crate::Limits::default(),
            None,
        )
        .expect("lower base");

        let mut types = crate::ty::Types::default();
        let mut diags = Vec::new();
        let items = crate::items::collect_program(
            &[ModuleInput {
                path: "m".into(),
                ast: &base_ast,
            }],
            &mut types,
            &mut diags,
        );
        assert!(diags.is_empty());
        let empty_thir: [Option<std::rc::Rc<crate::thir::ThirFn>>; 0] = [];
        let mut mono = crate::build::Mono::new(
            &items,
            &mut types,
            &empty_thir,
            &mut diags,
            crate::Limits::default(),
            None,
        );
        mono.lower_foreigns();
        let is_ct = vec![false; items.fns.len()];
        let pre = pre_register_non_generic_items(&mut mono, &is_ct);
        let curr_fn_id = pre.root_fn_ids[0].expect("registered touch root");

        // 1. Mutate `is_linear` on prev_module's `Item` ADT: remap MUST reject and roll back cleanly.
        let mut flagged_mod = lowered.module.clone();
        let item_adt_id = (0..flagged_mod.tys.adt_count())
            .map(|i| AdtId(i as u32))
            .find(|&id| flagged_mod.tys.adt(id).name.ends_with("Item"))
            .expect("Item adt");
        let mut altered = flagged_mod.tys.adt(item_adt_id).clone();
        altered.is_linear = !altered.is_linear;
        flagged_mod.tys.set_adt(item_adt_id, altered);
        let prev_idx_flag = PrevModuleIndex::new(&flagged_mod, &lowered.source_map, None);
        let statics_before = mono.module.statics.len();
        let smaps_before = mono.source_map.functions.len();
        let res_flag = try_reuse_root_fn(
            &prev_idx_flag,
            &items.fns[0].name,
            curr_fn_id,
            &pre.root_by_name,
            &pre.adt_by_name,
            &pre.foreign_by_sym,
            None,
            &mut mono,
        );
        assert!(
            res_flag.is_none(),
            "AdtDef is_linear mismatch must reject root reuse"
        );
        assert_eq!(mono.module.statics.len(), statics_before);
        assert_eq!(mono.source_map.functions.len(), smaps_before);

        // 2. Ambiguous (duplicate) ADT name in `curr_adt_by_name` (`None`) must reject cleanly.
        let mut dup_adts = pre.adt_by_name.clone();
        for v in dup_adts.values_mut() {
            *v = None;
        }
        let prev_idx_ok = PrevModuleIndex::new(&lowered.module, &lowered.source_map, None);
        let res_dup_adt = try_reuse_root_fn(
            &prev_idx_ok,
            &items.fns[0].name,
            curr_fn_id,
            &pre.root_by_name,
            &dup_adts,
            &pre.foreign_by_sym,
            None,
            &mut mono,
        );
        assert!(
            res_dup_adt.is_none(),
            "duplicate/ambiguous ADT mapping must reject root reuse"
        );

        // 3. Forged out-of-bounds TyId inside prev_module must return None instead of panicking.
        let mut oob_mod = lowered.module.clone();
        oob_mod.functions[0].sig.result = TyId(999_999);
        let prev_idx_oob = PrevModuleIndex::new(&oob_mod, &lowered.source_map, None);
        let res_oob = try_reuse_root_fn(
            &prev_idx_oob,
            &items.fns[0].name,
            curr_fn_id,
            &pre.root_by_name,
            &pre.adt_by_name,
            &pre.foreign_by_sym,
            None,
            &mut mono,
        );
        assert!(
            res_oob.is_none(),
            "out-of-bounds TyId in forged baseline must fail closed without panicking"
        );
    }
}
