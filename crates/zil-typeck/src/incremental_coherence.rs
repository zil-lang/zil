//! Fine-grained per-trait / per-type coherence fingerprinting for incremental
//! compilation (`G10.9`).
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
//! 2. **Strict Linear Termination**:
//!    Each module `M` scans its AST once (visiting every AST node at most once) and runs
//!    a BFS over pre-indexed item references guarded by a unified `visited_targets: HashSet<ItemTarget>`
//!    covering both `Local` and `Builtin` targets, hashing ONLY the coherence buckets
//!    intersecting `M`'s reachable set.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use zil_base::{Fingerprint, FingerprintBuilder};
use zil_syntax::ast;

use crate::ModuleInput;
use crate::incremental::{ModulePrivateCallees, hash_impl_entry, hash_str};
use crate::suspend_summary::ModuleSuspendSummary;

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

pub(crate) fn is_primitive_scalar_name(name: &str) -> bool {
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
    /// For each item `(mod_idx, item_name)`: member names referenced by default/const expressions.
    item_members: HashMap<(usize, String), BTreeSet<String>>,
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
        priv_callees: &[Option<ModulePrivateCallees>],
        cached_impl_fps: &[Option<std::sync::Arc<[Fingerprint]>>],
    ) -> Self {
        let has_any_impl = modules.iter().any(|m| {
            m.ast
                .items
                .iter()
                .any(|item| matches!(item.kind, ast::ItemKind::Impl(_)))
        });
        if !has_any_impl {
            static EMPTY_COHERENCE_FP: std::sync::OnceLock<Fingerprint> =
                std::sync::OnceLock::new();
            let empty_mod_coherence_fp = *EMPTY_COHERENCE_FP.get_or_init(|| {
                let mut hfb = FingerprintBuilder::new();
                hfb.update(b"zil-coh-fb-v3\0");
                hfb.update(&0u64.to_le_bytes());
                let global_fallback_fp = hfb.digest();
                let mut hc = FingerprintBuilder::new();
                hc.update(b"zil-mod-coherence-v3\0");
                hc.update(&global_fallback_fp.0);
                hc.update(&0u64.to_le_bytes());
                hc.update(&0u64.to_le_bytes());
                hc.update(&0u64.to_le_bytes());
                hc.digest()
            });
            return Self {
                empty_mod_coherence_fp,
                has_any_bucket: false,
                module_coherence_fps: Vec::new(),
            };
        }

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
                        if let Some(a) = alias
                            && let Some(tgt) = m.resolve_import_target(imp, &path_to_mod)
                        {
                            info.import_aliases.insert(a, tgt);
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
        let empty_priv = ModulePrivateCallees::default();
        for (mi, m) in modules.iter().enumerate() {
            let src = source_texts.get(mi).copied().unwrap_or("");
            let susp = suspend_summaries.get(mi).unwrap_or(&empty_susp);
            let pcal = priv_callees
                .get(mi)
                .and_then(Option::as_ref)
                .unwrap_or(&empty_priv);
            let pre_fps = cached_impl_fps.get(mi).and_then(Option::as_deref);
            let mut impl_ordinal = 0usize;
            for item in &m.ast.items {
                let ast::ItemKind::Impl(imp) = &item.kind else {
                    continue;
                };
                let imp_fp = if let Some(fp) = pre_fps.and_then(|s| s.get(impl_ordinal).copied()) {
                    fp
                } else {
                    let mut hi = FingerprintBuilder::new();
                    hi.update(b"zil-coherence-impl-v3\0");
                    hash_str(&mut hi, &m.path);
                    let mod_imports_fp = crate::incremental::resolved_imports_fp(m, modules);
                    hi.update(&mod_imports_fp.0);
                    hash_impl_entry(&mut hi, imp, &item.attributes, src, susp, pcal);
                    hi.digest()
                };
                impl_ordinal += 1;

                let mut impl_type_params: Vec<&str> = Vec::new();
                for gp in &imp.generics {
                    if matches!(gp.kind, ast::GenericParamKind::Type(_)) {
                        impl_type_params.push(gp.name.as_str());
                    }
                }

                // Collect referenced items from this impl's signatures for BFS closure.
                let mut sig_refs = Vec::new();
                let mut tc = TargetCollector {
                    mod_idx: mi,
                    path_to_mod: &path_to_mod,
                    mod_infos: &mod_infos,
                    out: &mut sig_refs,
                };
                tc.type_ref(&imp.target);
                if let Some(tt) = &imp.trait_type {
                    tc.type_ref(tt);
                }
                for mem in &imp.members {
                    match &mem.kind {
                        ast::ItemKind::Function(f) => {
                            if imp.trait_type.is_some() || mem.public {
                                tc.fn_sig(f);
                            }
                        }
                        ast::ItemKind::TypeAlias(ta) => {
                            if let Some(v) = &ta.value {
                                tc.type_ref(v);
                            }
                        }
                        ast::ItemKind::Const(c) => {
                            if let Some(t) = &c.ty {
                                tc.type_ref(t);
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
                        trait_entries
                            .entry(tkey_trait.clone())
                            .or_default()
                            .push(imp_fp);

                        if let Some(tkey_target) = target_key {
                            type_entries
                                .entry(tkey_target.clone())
                                .or_default()
                                .push(imp_fp);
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
                        } else if is_lang_trait_key(&tkey_trait) {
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
                    } else {
                        fallback_entries.push(imp_fp);
                    }
                } else if let Some(tkey_target) = target_key {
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
        let mut item_members: HashMap<(usize, String), BTreeSet<String>> = HashMap::new();
        for (mi, m) in modules.iter().enumerate() {
            for item in &m.ast.items {
                let mut refs = Vec::new();
                let mut members = BTreeSet::new();
                let key_name = match &item.kind {
                    ast::ItemKind::Function(f) => {
                        let mut tc = TargetCollector {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out: &mut refs,
                        };
                        tc.fn_sig(f);
                        Some(f.name.clone())
                    }
                    ast::ItemKind::Extern { function, .. } => {
                        let mut tc = TargetCollector {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out: &mut refs,
                        };
                        tc.fn_sig(function);
                        Some(function.name.clone())
                    }
                    ast::ItemKind::Aggregate(agg) => {
                        {
                            let mut tc = TargetCollector {
                                mod_idx: mi,
                                path_to_mod: &path_to_mod,
                                mod_infos: &mod_infos,
                                out: &mut refs,
                            };
                            tc.generic_params(&agg.generics);
                            for fld in &agg.fields {
                                tc.type_ref(&fld.ty);
                            }
                            for mem in &agg.methods {
                                if mem.public
                                    && let ast::ItemKind::Function(f) = &mem.kind
                                {
                                    tc.fn_sig(f);
                                }
                            }
                        }
                        let mut scanner = RefScanner {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out_targets: &mut refs,
                            out_members: &mut members,
                        };
                        for fld in &agg.fields {
                            if let Some(def) = &fld.default {
                                scanner.expr(def);
                            }
                        }
                        Some(agg.name.clone())
                    }
                    ast::ItemKind::Enum(en) => {
                        {
                            let mut tc = TargetCollector {
                                mod_idx: mi,
                                path_to_mod: &path_to_mod,
                                mod_infos: &mod_infos,
                                out: &mut refs,
                            };
                            tc.generic_params(&en.generics);
                            for v in &en.variants {
                                match &v.fields {
                                    ast::VariantFields::Unit => {}
                                    ast::VariantFields::Tuple(fs) => {
                                        for f in fs {
                                            tc.type_ref(&f.ty);
                                        }
                                    }
                                    ast::VariantFields::Record(fs) => {
                                        for f in fs {
                                            tc.type_ref(&f.ty);
                                        }
                                    }
                                }
                            }
                        }
                        let mut scanner = RefScanner {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out_targets: &mut refs,
                            out_members: &mut members,
                        };
                        for v in &en.variants {
                            if let ast::VariantFields::Record(fs) = &v.fields {
                                for f in fs {
                                    if let Some(def) = &f.default {
                                        scanner.expr(def);
                                    }
                                }
                            }
                        }
                        Some(en.name.clone())
                    }
                    ast::ItemKind::Trait(tr) => {
                        let mut tc = TargetCollector {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out: &mut refs,
                        };
                        tc.generic_params(&tr.generics);
                        for b in &tr.bounds {
                            tc.type_ref(b);
                        }
                        for mem in &tr.members {
                            match &mem.kind {
                                ast::ItemKind::Function(f) => tc.fn_sig(f),
                                ast::ItemKind::TypeAlias(ta) => {
                                    for b in &ta.bounds {
                                        tc.type_ref(b);
                                    }
                                    if let Some(v) = &ta.value {
                                        tc.type_ref(v);
                                    }
                                }
                                ast::ItemKind::Const(c) => {
                                    if let Some(t) = &c.ty {
                                        tc.type_ref(t);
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
                        Some(tr.name.clone())
                    }
                    ast::ItemKind::TypeAlias(ta) => {
                        let mut tc = TargetCollector {
                            mod_idx: mi,
                            path_to_mod: &path_to_mod,
                            mod_infos: &mod_infos,
                            out: &mut refs,
                        };
                        tc.generic_params(&ta.generics);
                        for b in &ta.bounds {
                            tc.type_ref(b);
                        }
                        if let Some(v) = &ta.value {
                            tc.type_ref(v);
                        }
                        Some(ta.name.clone())
                    }
                    ast::ItemKind::Const(c) => {
                        if let Some(t) = &c.ty {
                            let mut tc = TargetCollector {
                                mod_idx: mi,
                                path_to_mod: &path_to_mod,
                                mod_infos: &mod_infos,
                                out: &mut refs,
                            };
                            tc.type_ref(t);
                        }
                        if let Some(v) = &c.value {
                            let mut scanner = RefScanner {
                                mod_idx: mi,
                                path_to_mod: &path_to_mod,
                                mod_infos: &mod_infos,
                                out_targets: &mut refs,
                                out_members: &mut members,
                            };
                            scanner.expr(v);
                        }
                        Some(c.name.clone())
                    }
                    ast::ItemKind::Import(_) | ast::ItemKind::Impl(_) | ast::ItemKind::Meta(_) => {
                        None
                    }
                };
                if let Some(name) = key_name {
                    if !members.is_empty() {
                        item_members.insert((mi, name.clone()), members);
                    }
                    item_refs.insert((mi, name), refs);
                }
            }
        }
        let dep_graph = ItemDepGraph {
            item_refs,
            item_members,
            type_impl_refs,
        };

        // 4. Compute each module's fine-grained coherence fingerprint via one linear AST scan
        //    + cycle-safe BFS closure over reachable items (`visited_targets` guards every target).
        let mut module_coherence_fps = Vec::with_capacity(mod_count);
        for (mi, m) in modules.iter().enumerate() {
            let mut direct_targets: Vec<ItemTarget> = Vec::new();
            let mut ref_members: BTreeSet<String> = BTreeSet::new();
            {
                let mut scanner = RefScanner {
                    mod_idx: mi,
                    path_to_mod: &path_to_mod,
                    mod_infos: &mod_infos,
                    out_targets: &mut direct_targets,
                    out_members: &mut ref_members,
                };
                scanner.module(m.ast);
            }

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
                        if let Some(mems) = dep_graph.item_members.get(&(tmod, name.clone())) {
                            ref_members.extend(mems.iter().cloned());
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

struct TargetCollector<'a, 'b> {
    mod_idx: usize,
    path_to_mod: &'b HashMap<&'a str, usize>,
    mod_infos: &'b [ModuleCoherenceInfo<'a>],
    out: &'b mut Vec<ItemTarget>,
}

impl TargetCollector<'_, '_> {
    fn generic_params(&mut self, gs: &[ast::GenericParam]) {
        for g in gs {
            match &g.kind {
                ast::GenericParamKind::Type(bs) => {
                    for b in bs {
                        self.type_ref(b);
                    }
                }
                ast::GenericParamKind::Const(t) => self.type_ref(t),
                ast::GenericParamKind::Scope => {}
            }
        }
    }

    fn bound_clauses(&mut self, clauses: &[ast::BoundClause]) {
        for c in clauses {
            match &c.subject {
                ast::BoundSubject::Type(t) => self.type_ref(t),
                ast::BoundSubject::Scope(_) => {}
            }
            for b in &c.bounds {
                self.type_ref(b);
            }
        }
    }

    fn fn_sig(&mut self, f: &ast::Function) {
        self.generic_params(&f.generics);
        for p in &f.params {
            self.type_ref(&p.ty);
        }
        if let Some(rt) = &f.return_type {
            self.type_ref(rt);
        }
        self.bound_clauses(&f.where_clause);
    }

    fn generic_arg(&mut self, arg: &ast::GenericArg) {
        match arg {
            ast::GenericArg::Type(t) => self.type_ref(t),
            ast::GenericArg::AssociatedBinding(b) => self.dyn_binding(b),
            ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => {}
        }
    }

    fn dyn_binding(&mut self, b: &ast::DynBinding) {
        match &b.kind {
            ast::DynBindingKind::Type { value, .. } => self.type_ref(value),
            ast::DynBindingKind::Constant { ty, .. } => self.type_ref(ty),
            ast::DynBindingKind::Method { arguments, .. } => {
                for a in arguments {
                    self.generic_arg(a);
                }
            }
        }
    }

    fn type_ref(&mut self, ty: &ast::TypeRef) {
        match &ty.kind {
            ast::TypeKind::Named { path, args } => {
                if let Some(t) =
                    resolve_path_to_target(self.mod_idx, path, self.path_to_mod, self.mod_infos)
                {
                    self.out.push(t);
                }
                for a in args {
                    self.generic_arg(a);
                }
            }
            ast::TypeKind::Dyn {
                path,
                args,
                bindings,
            } => {
                if let Some(t) =
                    resolve_path_to_target(self.mod_idx, path, self.path_to_mod, self.mod_infos)
                {
                    self.out.push(t);
                }
                for a in args {
                    self.generic_arg(a);
                }
                for b in bindings {
                    self.dyn_binding(b);
                }
            }
            ast::TypeKind::Ref { ty: inner, .. }
            | ast::TypeKind::ScopePtr { ty: inner, .. }
            | ast::TypeKind::RawPtr { ty: inner, .. }
            | ast::TypeKind::Group(inner)
            | ast::TypeKind::Relaxed(inner)
            | ast::TypeKind::Optional { ty: inner }
            | ast::TypeKind::Array { element: inner, .. }
            | ast::TypeKind::ForScope { ty: inner, .. } => self.type_ref(inner),
            ast::TypeKind::Tuple(ts)
            | ast::TypeKind::Union(ts)
            | ast::TypeKind::AnonymousBound(ts) => {
                for t in ts {
                    self.type_ref(t);
                }
            }
            ast::TypeKind::ErrorUnion { ok, err } => {
                self.type_ref(ok);
                self.type_ref(err);
            }
            ast::TypeKind::Function { params, result, .. }
            | ast::TypeKind::ForeignFunction { params, result, .. }
            | ast::TypeKind::Callable { params, result, .. } => {
                for p in params {
                    self.type_ref(p);
                }
                self.type_ref(result);
            }
            ast::TypeKind::Wildcard
            | ast::TypeKind::MetaEval(_)
            | ast::TypeKind::MetaSplice(_)
            | ast::TypeKind::MetaBlock(_) => {}
        }
    }
}

/// Strictly single-pass linear AST scanner collecting direct item targets and member names.
struct RefScanner<'a, 'b> {
    mod_idx: usize,
    path_to_mod: &'b HashMap<&'a str, usize>,
    mod_infos: &'b [ModuleCoherenceInfo<'a>],
    out_targets: &'b mut Vec<ItemTarget>,
    out_members: &'b mut BTreeSet<String>,
}

impl RefScanner<'_, '_> {
    fn tc(&mut self) -> TargetCollector<'_, '_> {
        TargetCollector {
            mod_idx: self.mod_idx,
            path_to_mod: self.path_to_mod,
            mod_infos: self.mod_infos,
            out: self.out_targets,
        }
    }

    fn module(&mut self, ast_mod: &ast::Module) {
        for item in &ast_mod.items {
            self.item(item);
        }
    }

    fn item(&mut self, item: &ast::Item) {
        match &item.kind {
            ast::ItemKind::Function(f) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, f.name.clone()));
                self.func(f);
            }
            ast::ItemKind::Aggregate(agg) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, agg.name.clone()));
                for f in &agg.fields {
                    if let Some(def) = &f.default {
                        self.expr(def);
                    }
                }
                for m in &agg.methods {
                    self.item(m);
                }
            }
            ast::ItemKind::Enum(en) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, en.name.clone()));
                for v in &en.variants {
                    if let ast::VariantFields::Record(fs) = &v.fields {
                        for f in fs {
                            if let Some(def) = &f.default {
                                self.expr(def);
                            }
                        }
                    }
                }
            }
            ast::ItemKind::Trait(tr) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, tr.name.clone()));
                for m in &tr.members {
                    self.item(m);
                }
            }
            ast::ItemKind::Impl(imp) => {
                self.tc().generic_params(&imp.generics);
                if let Some(tt) = &imp.trait_type {
                    self.tc().type_ref(tt);
                }
                self.tc().type_ref(&imp.target);
                self.tc().bound_clauses(&imp.where_clause);
                for m in &imp.members {
                    self.item(m);
                }
            }
            ast::ItemKind::TypeAlias(ta) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, ta.name.clone()));
            }
            ast::ItemKind::Const(c) => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, c.name.clone()));
                if let Some(v) = &c.value {
                    self.expr(v);
                }
            }
            ast::ItemKind::Extern { function, .. } => {
                self.out_targets
                    .push(ItemTarget::Local(self.mod_idx, function.name.clone()));
            }
            ast::ItemKind::Import(_) | ast::ItemKind::Meta(_) => {}
        }
    }

    fn func(&mut self, f: &ast::Function) {
        self.tc().fn_sig(f);
        match &f.body {
            ast::FunctionBody::Block(b) => self.block(b),
            ast::FunctionBody::Expression(e) => self.expr(e),
            ast::FunctionBody::Declaration => {}
        }
    }

    fn block(&mut self, block: &ast::Block) {
        for stmt in &block.statements {
            self.stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.expr(tail);
        }
    }

    fn stmt(&mut self, stmt: &ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Binding {
                pattern, ty, value, ..
            } => {
                self.pattern(pattern);
                if let Some(t) = ty {
                    self.tc().type_ref(t);
                }
                self.expr(value);
            }
            ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => self.expr(e),
            ast::StmtKind::Defer(b) => self.block(b),
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                self.expr(target);
                self.expr(value);
            }
            ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
        }
    }

    fn cond(&mut self, cond: &ast::Condition) {
        match cond {
            ast::Condition::Expression(e) => self.expr(e),
            ast::Condition::Let { pattern, value } => {
                self.pattern(pattern);
                self.expr(value);
            }
        }
    }

    fn pattern(&mut self, pat: &ast::Pattern) {
        match &pat.kind {
            ast::PatternKind::Constructor {
                path, arguments, ..
            } => {
                if let Some(t) =
                    resolve_path_to_target(self.mod_idx, path, self.path_to_mod, self.mod_infos)
                {
                    self.out_targets.push(t);
                }
                if path.len() >= 2
                    && let Some(t) = resolve_path_to_target(
                        self.mod_idx,
                        &path[..path.len() - 1],
                        self.path_to_mod,
                        self.mod_infos,
                    )
                {
                    self.out_targets.push(t);
                }
                for a in arguments {
                    self.pattern(a);
                }
            }
            ast::PatternKind::RecordConstructor { path, fields, .. } => {
                if let Some(t) =
                    resolve_path_to_target(self.mod_idx, path, self.path_to_mod, self.mod_infos)
                {
                    self.out_targets.push(t);
                }
                if path.len() >= 2
                    && let Some(t) = resolve_path_to_target(
                        self.mod_idx,
                        &path[..path.len() - 1],
                        self.path_to_mod,
                        self.mod_infos,
                    )
                {
                    self.out_targets.push(t);
                }
                for f in fields {
                    self.pattern(&f.pattern);
                }
            }
            ast::PatternKind::BindRef { pattern, .. }
            | ast::PatternKind::BindSome { pattern }
            | ast::PatternKind::Deref { pattern, .. }
            | ast::PatternKind::ErrorArm { pattern, .. } => self.pattern(pattern),
            ast::PatternKind::Tuple(ps) => {
                for p in ps {
                    self.pattern(p);
                }
            }
            ast::PatternKind::Literal(lit) => self.record_literal(lit),
            ast::PatternKind::Name(_) | ast::PatternKind::Wildcard => {}
        }
    }

    fn record_literal(&mut self, lit: &ast::Literal) {
        match lit {
            ast::Literal::Integer(text) => {
                const INT_SUFFIXES: [&str; 12] = [
                    "isize", "usize", "i128", "u128", "i64", "u64", "i32", "u32", "i16", "u16",
                    "i8", "u8",
                ];
                if let Some(&suf) = INT_SUFFIXES.iter().find(|&&s| text.ends_with(s)) {
                    self.out_targets.push(ItemTarget::Builtin(suf.to_string()));
                } else {
                    self.out_targets
                        .push(ItemTarget::Builtin("i32".to_string()));
                    self.out_targets
                        .push(ItemTarget::Builtin("i64".to_string()));
                    self.out_targets
                        .push(ItemTarget::Builtin("usize".to_string()));
                }
            }
            ast::Literal::Float(text) => {
                if text.ends_with("f32") {
                    self.out_targets
                        .push(ItemTarget::Builtin("f32".to_string()));
                } else if text.ends_with("f64") {
                    self.out_targets
                        .push(ItemTarget::Builtin("f64".to_string()));
                } else {
                    self.out_targets
                        .push(ItemTarget::Builtin("f64".to_string()));
                    self.out_targets
                        .push(ItemTarget::Builtin("f32".to_string()));
                }
            }
            ast::Literal::String(_) => {
                self.out_targets
                    .push(ItemTarget::Builtin("str".to_string()));
            }
            ast::Literal::Char(_) | ast::Literal::ByteChar(_) => {
                self.out_targets
                    .push(ItemTarget::Builtin("char".to_string()));
            }
            ast::Literal::Bool(_) => {
                self.out_targets
                    .push(ItemTarget::Builtin("bool".to_string()));
            }
        }
    }

    fn expr(&mut self, e: &ast::Expr) {
        match &e.kind {
            ast::ExprKind::Literal(lit) => self.record_literal(lit),
            ast::ExprKind::Name(n) => {
                if self.mod_infos[self.mod_idx]
                    .defined_types
                    .contains(n.as_str())
                    || self.mod_infos[self.mod_idx]
                        .defined_traits
                        .contains(n.as_str())
                {
                    self.out_targets
                        .push(ItemTarget::Local(self.mod_idx, n.clone()));
                } else if is_builtin_type_or_trait(n) {
                    self.out_targets.push(ItemTarget::Builtin(n.clone()));
                }
            }
            ast::ExprKind::ReceiverMember(m) => {
                self.out_members.insert(m.clone());
            }
            ast::ExprKind::Member { object, member } => {
                let mname = match member {
                    ast::MemberName::Name(s) => Some(s.as_str()),
                    ast::MemberName::Constrained { name, owner } => {
                        self.tc().type_ref(owner);
                        Some(name.as_str())
                    }
                    ast::MemberName::TupleIndex(_) => None,
                };
                if let Some(mn) = mname {
                    self.out_members.insert(mn.to_string());
                    if let ast::ExprKind::Name(alias) = &object.kind
                        && let Some(&tgt_mod) = self.mod_infos[self.mod_idx]
                            .import_aliases
                            .get(alias.as_str())
                    {
                        self.out_targets
                            .push(ItemTarget::Local(tgt_mod, mn.to_string()));
                    }
                }
                self.expr(object);
            }
            ast::ExprKind::Ascribed { ty, value } => {
                self.tc().type_ref(ty);
                self.expr(value);
            }
            ast::ExprKind::TypeApply { callee, arguments } => {
                self.expr(callee);
                for a in arguments {
                    self.tc().generic_arg(a);
                }
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                self.expr(expr);
                for step in postfix {
                    match step {
                        ast::ChainStep::Member { member, .. } => match member {
                            ast::MemberName::Name(s) => {
                                self.out_members.insert(s.clone());
                            }
                            ast::MemberName::Constrained { name, owner } => {
                                self.out_members.insert(name.clone());
                                self.tc().type_ref(owner);
                            }
                            ast::MemberName::TupleIndex(_) => {}
                        },
                        ast::ChainStep::Index { index, .. } => self.expr(index),
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.expr(s);
                            }
                            if let Some(e) = end {
                                self.expr(e);
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.expr(&a.value);
                            }
                        }
                        ast::ChainStep::TypeApply { arguments, .. } => {
                            for a in arguments {
                                self.tc().generic_arg(a);
                            }
                        }
                        ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::NumericCast { .. }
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
            | ast::ExprKind::NumericCast { expr: x, .. } => self.expr(x),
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
                self.expr(left);
                self.expr(right);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                self.expr(object);
                if let Some(s) = start {
                    self.expr(s);
                }
                if let Some(e) = end {
                    self.expr(e);
                }
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                self.expr(value);
                self.expr(length);
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.expr(callee);
                for a in arguments {
                    self.expr(&a.value);
                }
            }
            ast::ExprKind::Tuple(es) | ast::ExprKind::Array(es) => {
                for x in es {
                    self.expr(x);
                }
            }
            ast::ExprKind::Record { ty, base, fields } => {
                if let Some(t) = ty {
                    self.expr(t);
                }
                if let Some(b) = base {
                    self.expr(b);
                }
                for f in fields {
                    self.out_members.insert(f.name.clone());
                    if let Some(v) = &f.value {
                        self.expr(v);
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
                        self.tc().type_ref(t);
                    }
                }
                if let Some(rt) = return_type {
                    self.tc().type_ref(rt);
                }
                self.expr(body);
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.cond(condition);
                self.block(then_body);
                if let Some(eb) = else_body {
                    self.expr(eb);
                }
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                self.cond(condition);
                self.block(body);
            }
            ast::ExprKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                if let Some(&iter_mod) = self.path_to_mod.get("std.iter") {
                    self.out_targets
                        .push(ItemTarget::Local(iter_mod, "Iterator".to_string()));
                    self.out_targets
                        .push(ItemTarget::Local(iter_mod, "Close".to_string()));
                }
                self.out_members.insert("next".to_string());
                self.out_members.insert("close".to_string());
                self.pattern(pattern);
                self.expr(iterable);
                self.block(body);
            }
            ast::ExprKind::Match { value, arms } => {
                self.expr(value);
                for a in arms {
                    self.pattern(&a.pattern);
                    if let Some(g) = &a.guard {
                        self.expr(g);
                    }
                    self.expr(&a.body);
                }
            }
            ast::ExprKind::Merge { body, .. }
            | ast::ExprKind::SyncBlock { block: body }
            | ast::ExprKind::SerialBlock { body, .. }
            | ast::ExprKind::Block { block: body, .. }
            | ast::ExprKind::Loop { body, .. }
            | ast::ExprKind::Unsafe(body)
            | ast::ExprKind::MetaBlock { block: body, .. } => self.block(body),
            ast::ExprKind::Go { body, .. } => match body {
                ast::GoBody::Expr(ex) => self.expr(ex),
                ast::GoBody::Block(b) => self.block(b),
            },
            ast::ExprKind::Select { arms } => {
                for a in arms {
                    self.pattern(&a.pattern);
                    self.expr(&a.candidate);
                    self.expr(&a.handler);
                }
            }
            ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
                if let Some(x) = opt {
                    self.expr(x);
                }
            }
            ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }
}
