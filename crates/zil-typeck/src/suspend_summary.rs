//! Program-wide AST-aware suspend reachability summary using resolved callee
//! and receiver identities.
//!
//! Used by `incremental.rs` (export signature fingerprinting) and
//! `effective_sig.rs` (cross-package `may_suspend` extraction). Unlike raw
//! identifier scanning or bare method-name heuristics, this analysis resolves
//! module imports, struct field types, function return types, built-in `Task`
//! handles, `Box<dyn Trait>`, generic trait bounds, and intra-/cross-module
//! callable parameter forwarding in linear `O(V + E)` time.

use std::collections::{HashMap, HashSet};
use zil_syntax::ast;

use crate::ModuleInput;

/// Per-module transitive suspend reachability summary.
///
/// Keyed by AST function node pointer (`*const ast::Function as usize`) valid
/// for the lifetime of the input `&ast::Module`s.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ModuleSuspendSummary {
    suspending_fns: HashSet<usize>,
    /// Functions that directly or transitively enter a `serial @w { ... }` block.
    serial_fns: HashSet<usize>,
    /// Callable parameter indices transitively invoked by each function (including
    /// through nested closures and intra-/cross-module forwarding).
    invoked_params: HashMap<usize, Vec<usize>>,
    /// `(param_index, method_name)` pairs transitively invoked on each function's
    /// parameters (including through `for`-loop `next`/`close`, nested closures, and forwarding).
    invoked_param_methods: HashMap<usize, Vec<(usize, String)>>,
}

impl ModuleSuspendSummary {
    pub(crate) fn may_suspend(&self, f: &ast::Function) -> bool {
        self.suspending_fns
            .contains(&(f as *const ast::Function as usize))
    }

    pub(crate) fn enters_serial(&self, f: &ast::Function) -> bool {
        self.serial_fns
            .contains(&(f as *const ast::Function as usize))
    }

    pub(crate) fn invoked_params(&self, f: &ast::Function) -> &[usize] {
        self.invoked_params
            .get(&(f as *const ast::Function as usize))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn invoked_param_methods(&self, f: &ast::Function) -> &[(usize, String)] {
        self.invoked_param_methods
            .get(&(f as *const ast::Function as usize))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Built-in free-function language intrinsics that directly suspend the current
/// task. Member calls (`x.wait()`, `x.cancel()`, `x.sleep()`, etc.) are NEVER
/// matched by bare name here — they are resolved via receiver/callee identity.
fn is_direct_suspend_intrinsic(name: &str) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TypeOrigin<'a> {
    /// Built-in `Task<...>` handle (produced by `go { ... }` or typed `Task<T>`
    /// when not shadowed by a user type named `Task` in the same module).
    BuiltinTask,
    /// Type defined in loaded module `mod_idx`.
    Local { mod_idx: usize, name: &'a str },
    /// Type imported from an external module that is not present in `modules`
    /// (occurs only in single-module `compute_module_suspend_summary` calls).
    ExternalModule,
}

#[derive(Clone, Debug)]
enum AstCallTarget<'a> {
    /// Direct invocation of a known graph node (e.g. a local closure variable or IIFE).
    DirectNode(usize),
    Free {
        mod_idx: usize,
        name: &'a str,
    },
    Qualified {
        mod_idx: usize,
        owner: &'a str,
        method: &'a str,
    },
    UnresolvedMethod {
        mod_idx: usize,
        method: &'a str,
    },
    /// Implicit `for`-loop `close(self)` targeting ONLY `impl std.iter.Close for owner`.
    StdIterClose {
        mod_idx: usize,
        owner: &'a str,
    },
    /// Implicit `for`-loop `close(self)` with unresolved receiver type, targeting ONLY
    /// `impl std.iter.Close` blocks in `mod_idx` (never inherent `fn close(self)`).
    UnresolvedStdIterClose {
        mod_idx: usize,
    },
    /// Call targeting an imported module not present in the loaded `modules` slice.
    ExternalUnloaded,
}

#[derive(Clone)]
struct RecordedCall<'a> {
    target: AstCallTarget<'a>,
    /// `(callee_arg_index, (owner_node, owner_param_index))` when forwarding a parameter.
    forwarded_params: Vec<(usize, (usize, usize))>,
    /// `(callee_arg_index, closure_node_id)` when passing a closure value as an argument.
    closure_args: Vec<(usize, usize)>,
}

struct ArgMeta {
    forwarded: Vec<(usize, (usize, usize))>,
    closures: Vec<(usize, usize)>,
}

struct NodeCallInfo<'a> {
    enclosing_fn_with_sync: bool,
    direct_suspend: bool,
    direct_serial: bool,
    calls: Vec<RecordedCall<'a>>,
    /// `(owner_node, param_index)` pairs directly invoked as callables inside this node.
    direct_invoked_params: Vec<(usize, usize)>,
    /// `((owner_node, param_index), method_name)` pairs directly called on a parameter inside this node.
    direct_param_methods: Vec<((usize, usize), &'a str)>,
}

pub(crate) fn extract_type_tail(ty: &ast::TypeRef) -> Option<&str> {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            let last = path.last()?.as_str();
            if last == "Box"
                && let Some(ast::GenericArg::Type(inner)) = args.first()
            {
                return extract_type_tail(inner);
            }
            Some(last)
        }
        ast::TypeKind::Dyn { path, .. } => path.last().map(String::as_str),
        ast::TypeKind::Ref { ty: target, .. }
        | ast::TypeKind::ScopePtr { ty: target, .. }
        | ast::TypeKind::RawPtr { ty: target, .. }
        | ast::TypeKind::Group(target)
        | ast::TypeKind::Optional { ty: target }
        | ast::TypeKind::Relaxed(target) => extract_type_tail(target),
        ast::TypeKind::ErrorUnion { ok, .. } => extract_type_tail(ok),
        ast::TypeKind::Array { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

fn extract_type_path(ty: &ast::TypeRef) -> Option<&[String]> {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            let last = path.last()?.as_str();
            if last == "Box"
                && let Some(ast::GenericArg::Type(inner)) = args.first()
            {
                return extract_type_path(inner);
            }
            Some(path.as_slice())
        }
        ast::TypeKind::Dyn { path, .. } => Some(path.as_slice()),
        ast::TypeKind::Ref { ty: target, .. }
        | ast::TypeKind::ScopePtr { ty: target, .. }
        | ast::TypeKind::RawPtr { ty: target, .. }
        | ast::TypeKind::Group(target)
        | ast::TypeKind::Optional { ty: target }
        | ast::TypeKind::Relaxed(target) => extract_type_path(target),
        ast::TypeKind::ErrorUnion { ok, .. } => extract_type_path(ok),
        ast::TypeKind::Array { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DynCallableShape {
    /// Does not denote or contain a dynamic callable.
    None,
    /// A container/wrapper (`Option`, `Vec`, `Array`, `Tuple`, `Struct`, etc.)
    /// whose elements or payload may hold a dynamic callable.
    Container,
    /// Directly denotes a dynamic callable value (`dyn Fn^/Fn~/Fn`, `&dyn Fn...`,
    /// `(dyn Fn...)@p`, `Box<dyn Fn...>`).
    Direct,
}

impl DynCallableShape {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Direct, _) | (_, Self::Direct) => Self::Direct,
            (Self::Container, _) | (_, Self::Container) => Self::Container,
            (Self::None, Self::None) => Self::None,
        }
    }

    fn unwrap_container(self) -> Self {
        match self {
            Self::None => Self::None,
            Self::Container | Self::Direct => Self::Direct,
        }
    }
}

struct ProgramIndex<'a> {
    /// Module paths indexed by `mod_idx`.
    mod_paths: Vec<String>,
    /// Loaded `std.iter` module index, if present in `modules`.
    std_iter_mod: Option<usize>,
    /// Per module: `alias -> Some(target_mod_idx)` if target is loaded, `None` if external.
    import_aliases: Vec<HashMap<&'a str, Option<usize>>>,
    /// Per module: `alias -> full imported module path` (e.g. `"iter" -> "std.iter"`).
    import_full_paths: Vec<HashMap<&'a str, String>>,
    /// Per module: names of types (struct/enum/trait/alias) declared in that module.
    defined_types: Vec<HashSet<&'a str>>,
    /// Per module: names of top-level functions declared in that module.
    defined_free_fns: Vec<HashSet<&'a str>>,
    /// `(mod_idx, struct_name, field_name) -> resolved field type origin`.
    field_types: HashMap<(usize, &'a str, &'a str), TypeOrigin<'a>>,
    /// `(mod_idx, struct_name, field_name) -> dynamic callable shape of the field type`.
    field_dyn_callable: HashMap<(usize, &'a str, &'a str), DynCallableShape>,
    /// `(mod_idx, owner_opt, fn_name) -> resolved return type origin`.
    fn_return_types: HashMap<(usize, Option<&'a str>, &'a str), TypeOrigin<'a>>,
    /// `(mod_idx, owner_opt, fn_name) -> dynamic callable shape of the return type`.
    fn_return_dyn_shape: HashMap<(usize, Option<&'a str>, &'a str), DynCallableShape>,
    /// `(mod_idx, adt_name) -> per type-generic-param AST bounds` (`spec/traits.md §4`).
    adt_generic_bounds: HashMap<(usize, &'a str), Vec<Vec<&'a ast::TypeRef>>>,
}

impl<'a> ProgramIndex<'a> {
    fn collect_implied_ast_bounds_from_ty(
        &self,
        mod_idx: usize,
        ty: &'a ast::TypeRef,
        owner: Option<TypeOrigin<'a>>,
        generic_trait_bounds: &mut HashMap<&'a str, Vec<TypeOrigin<'a>>>,
        generic_has_close_bound: &mut HashSet<&'a str>,
        depth: u32,
    ) {
        if depth > 16 {
            return;
        }
        match &ty.kind {
            ast::TypeKind::Named { path, args } => {
                if let Some(TypeOrigin::Local {
                    mod_idx: target_mod,
                    name: adt_name,
                }) = self.resolve_path(mod_idx, path, owner)
                    && let Some(adt_bounds) = self.adt_generic_bounds.get(&(target_mod, adt_name))
                {
                    let mut type_arg_idx = 0usize;
                    for a in args {
                        if let ast::GenericArg::Type(arg_ty) = a {
                            if let ast::TypeKind::Named {
                                path: apath,
                                args: aargs,
                            } = &arg_ty.kind
                                && aargs.is_empty()
                                && let [pname] = apath.as_slice()
                                && let Some(param_bounds) = adt_bounds.get(type_arg_idx)
                            {
                                for b in param_bounds {
                                    if self.is_std_iter_close_trait(target_mod, b) {
                                        generic_has_close_bound.insert(pname.as_str());
                                    }
                                    if let Some(borig) = self.resolve_type_ref(target_mod, b, None)
                                    {
                                        let entry =
                                            generic_trait_bounds.entry(pname.as_str()).or_default();
                                        if !entry.contains(&borig) {
                                            entry.push(borig);
                                        }
                                    }
                                }
                            }
                            self.collect_implied_ast_bounds_from_ty(
                                mod_idx,
                                arg_ty,
                                owner,
                                generic_trait_bounds,
                                generic_has_close_bound,
                                depth + 1,
                            );
                            type_arg_idx += 1;
                        }
                    }
                } else {
                    for a in args {
                        if let ast::GenericArg::Type(arg_ty) = a {
                            self.collect_implied_ast_bounds_from_ty(
                                mod_idx,
                                arg_ty,
                                owner,
                                generic_trait_bounds,
                                generic_has_close_bound,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            ast::TypeKind::Ref { ty: inner, .. }
            | ast::TypeKind::ScopePtr { ty: inner, .. }
            | ast::TypeKind::RawPtr { ty: inner, .. }
            | ast::TypeKind::Group(inner)
            | ast::TypeKind::Optional { ty: inner }
            | ast::TypeKind::Relaxed(inner)
            | ast::TypeKind::ForScope { ty: inner, .. }
            | ast::TypeKind::Array { element: inner, .. } => {
                self.collect_implied_ast_bounds_from_ty(
                    mod_idx,
                    inner,
                    owner,
                    generic_trait_bounds,
                    generic_has_close_bound,
                    depth + 1,
                );
            }
            ast::TypeKind::ErrorUnion { ok, err } => {
                self.collect_implied_ast_bounds_from_ty(
                    mod_idx,
                    ok,
                    owner,
                    generic_trait_bounds,
                    generic_has_close_bound,
                    depth + 1,
                );
                self.collect_implied_ast_bounds_from_ty(
                    mod_idx,
                    err,
                    owner,
                    generic_trait_bounds,
                    generic_has_close_bound,
                    depth + 1,
                );
            }
            ast::TypeKind::Tuple(ts) | ast::TypeKind::Union(ts) => {
                for t in ts {
                    self.collect_implied_ast_bounds_from_ty(
                        mod_idx,
                        t,
                        owner,
                        generic_trait_bounds,
                        generic_has_close_bound,
                        depth + 1,
                    );
                }
            }
            ast::TypeKind::Dyn { .. }
            | ast::TypeKind::Function { .. }
            | ast::TypeKind::ForeignFunction { .. }
            | ast::TypeKind::AnonymousBound(_)
            | ast::TypeKind::Callable { .. }
            | ast::TypeKind::Wildcard
            | ast::TypeKind::MetaEval(_)
            | ast::TypeKind::MetaSplice(_)
            | ast::TypeKind::MetaBlock(_) => {}
        }
    }

    fn is_std_iter_close_trait(&self, mod_idx: usize, trait_type: &ast::TypeRef) -> bool {
        let Some(path) = extract_type_path(trait_type) else {
            return false;
        };
        let Some(tail) = path.last().map(String::as_str) else {
            return false;
        };
        if tail != "Close" {
            return false;
        }
        match path.len() {
            1 => self.mod_paths[mod_idx] == "std.iter",
            2 => self.import_full_paths[mod_idx]
                .get(path[0].as_str())
                .is_some_and(|p| p == "std.iter"),
            3 => path[0] == "std" && path[1] == "iter",
            _ => false,
        }
    }

    fn resolve_path(
        &self,
        mod_idx: usize,
        path: &'a [String],
        owner: Option<TypeOrigin<'a>>,
    ) -> Option<TypeOrigin<'a>> {
        if path.is_empty() {
            return None;
        }
        if path.len() == 1 {
            let name = path[0].as_str();
            if name == "Self" {
                return owner;
            }
            if name == "Task" && !self.defined_types[mod_idx].contains("Task") {
                return Some(TypeOrigin::BuiltinTask);
            }
            return Some(TypeOrigin::Local { mod_idx, name });
        }
        let head = path[0].as_str();
        let tail = path.last()?.as_str();
        if let Some(&target) = self.import_aliases[mod_idx].get(head) {
            return match target {
                Some(target_m) => Some(TypeOrigin::Local {
                    mod_idx: target_m,
                    name: tail,
                }),
                None => Some(TypeOrigin::ExternalModule),
            };
        }
        Some(TypeOrigin::Local {
            mod_idx,
            name: tail,
        })
    }

    fn resolve_type_ref(
        &self,
        mod_idx: usize,
        ty: &'a ast::TypeRef,
        owner: Option<TypeOrigin<'a>>,
    ) -> Option<TypeOrigin<'a>> {
        let path = extract_type_path(ty)?;
        self.resolve_path(mod_idx, path, owner)
    }

    fn build(modules: &[ModuleInput<'a>]) -> Self {
        let n = modules.len();
        let mut path_to_mod: HashMap<&str, usize> = HashMap::with_capacity(n);
        let mut mod_paths: Vec<String> = Vec::with_capacity(n);
        for (i, m) in modules.iter().enumerate() {
            path_to_mod.insert(m.path.as_str(), i);
            mod_paths.push(m.path.clone());
        }
        let std_iter_mod = path_to_mod.get("std.iter").copied();

        let mut import_aliases = vec![HashMap::new(); n];
        let mut import_full_paths = vec![HashMap::new(); n];
        let mut defined_types = vec![HashSet::new(); n];
        let mut defined_free_fns = vec![HashSet::new(); n];

        for (i, m) in modules.iter().enumerate() {
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Import(imp) => {
                        let alias = imp
                            .alias
                            .as_deref()
                            .or_else(|| imp.path.last().map(String::as_str));
                        if let Some(a) = alias {
                            let target = m.resolve_import_target(imp, &path_to_mod);
                            let full = target
                                .and_then(|t| modules.get(t))
                                .map(|tm| tm.path.clone())
                                .unwrap_or_else(|| imp.path.join("."));
                            import_aliases[i].insert(a, target);
                            import_full_paths[i].insert(a, full);
                        }
                    }
                    ast::ItemKind::Aggregate(agg) => {
                        defined_types[i].insert(agg.name.as_str());
                    }
                    ast::ItemKind::Enum(en) => {
                        defined_types[i].insert(en.name.as_str());
                    }
                    ast::ItemKind::Trait(tr) => {
                        defined_types[i].insert(tr.name.as_str());
                    }
                    ast::ItemKind::TypeAlias(ta) => {
                        defined_types[i].insert(ta.name.as_str());
                    }
                    ast::ItemKind::Function(f) => {
                        defined_free_fns[i].insert(f.name.as_str());
                    }
                    ast::ItemKind::Impl(_)
                    | ast::ItemKind::Const(_)
                    | ast::ItemKind::Extern { .. }
                    | ast::ItemKind::Meta(_) => {}
                }
            }
        }

        let mut index = ProgramIndex {
            mod_paths,
            std_iter_mod,
            import_aliases,
            import_full_paths,
            defined_types,
            defined_free_fns,
            field_types: HashMap::new(),
            field_dyn_callable: HashMap::new(),
            fn_return_types: HashMap::new(),
            fn_return_dyn_shape: HashMap::new(),
            adt_generic_bounds: HashMap::new(),
        };

        for (i, m) in modules.iter().enumerate() {
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Function(f) => {
                        if let Some(rt) = &f.return_type {
                            if let Some(orig) = index.resolve_type_ref(i, rt, None) {
                                index
                                    .fn_return_types
                                    .insert((i, None, f.name.as_str()), orig);
                            }
                            let shape = ty_dyn_callable_shape(rt);
                            if shape != DynCallableShape::None {
                                index
                                    .fn_return_dyn_shape
                                    .insert((i, None, f.name.as_str()), shape);
                            }
                        }
                    }
                    ast::ItemKind::Aggregate(agg) => {
                        let gb: Vec<Vec<&'a ast::TypeRef>> =
                            agg.generics
                                .iter()
                                .filter_map(|gp| match &gp.kind {
                                    ast::GenericParamKind::Type(bs) => Some(bs.iter().collect()),
                                    ast::GenericParamKind::Scope
                                    | ast::GenericParamKind::Const(_) => None,
                                })
                                .collect();
                        if !gb.is_empty() {
                            index.adt_generic_bounds.insert((i, agg.name.as_str()), gb);
                        }
                        let self_orig = TypeOrigin::Local {
                            mod_idx: i,
                            name: agg.name.as_str(),
                        };
                        for fld in &agg.fields {
                            if let Some(orig) = index.resolve_type_ref(i, &fld.ty, Some(self_orig))
                            {
                                index
                                    .field_types
                                    .insert((i, agg.name.as_str(), fld.name.as_str()), orig);
                            }
                            let shape = ty_dyn_callable_shape(&fld.ty);
                            if shape != DynCallableShape::None {
                                index
                                    .field_dyn_callable
                                    .insert((i, agg.name.as_str(), fld.name.as_str()), shape);
                            }
                        }
                        for mem in &agg.methods {
                            if let ast::ItemKind::Function(f) = &mem.kind
                                && let Some(rt) = &f.return_type
                            {
                                if let Some(orig) = index.resolve_type_ref(i, rt, Some(self_orig)) {
                                    index.fn_return_types.insert(
                                        (i, Some(agg.name.as_str()), f.name.as_str()),
                                        orig,
                                    );
                                }
                                let shape = ty_dyn_callable_shape(rt);
                                if shape != DynCallableShape::None {
                                    index.fn_return_dyn_shape.insert(
                                        (i, Some(agg.name.as_str()), f.name.as_str()),
                                        shape,
                                    );
                                }
                            }
                        }
                    }
                    ast::ItemKind::Enum(en) => {
                        let gb: Vec<Vec<&'a ast::TypeRef>> =
                            en.generics
                                .iter()
                                .filter_map(|gp| match &gp.kind {
                                    ast::GenericParamKind::Type(bs) => Some(bs.iter().collect()),
                                    ast::GenericParamKind::Scope
                                    | ast::GenericParamKind::Const(_) => None,
                                })
                                .collect();
                        if !gb.is_empty() {
                            index.adt_generic_bounds.insert((i, en.name.as_str()), gb);
                        }
                    }
                    ast::ItemKind::Impl(imp) => {
                        let owner_orig = index.resolve_type_ref(i, &imp.target, None);
                        let owner_name = extract_type_tail(&imp.target);
                        if let Some(oname) = owner_name {
                            for mem in &imp.members {
                                if let ast::ItemKind::Function(f) = &mem.kind
                                    && let Some(rt) = &f.return_type
                                {
                                    if let Some(orig) = index.resolve_type_ref(i, rt, owner_orig) {
                                        index
                                            .fn_return_types
                                            .insert((i, Some(oname), f.name.as_str()), orig);
                                    }
                                    let shape = ty_dyn_callable_shape(rt);
                                    if shape != DynCallableShape::None {
                                        index
                                            .fn_return_dyn_shape
                                            .insert((i, Some(oname), f.name.as_str()), shape);
                                    }
                                }
                            }
                        }
                    }
                    ast::ItemKind::Trait(tr) => {
                        let self_orig = TypeOrigin::Local {
                            mod_idx: i,
                            name: tr.name.as_str(),
                        };
                        for mem in &tr.members {
                            if let ast::ItemKind::Function(f) = &mem.kind
                                && let Some(rt) = &f.return_type
                            {
                                if let Some(orig) = index.resolve_type_ref(i, rt, Some(self_orig)) {
                                    index
                                        .fn_return_types
                                        .insert((i, Some(tr.name.as_str()), f.name.as_str()), orig);
                                }
                                let shape = ty_dyn_callable_shape(rt);
                                if shape != DynCallableShape::None {
                                    index.fn_return_dyn_shape.insert(
                                        (i, Some(tr.name.as_str()), f.name.as_str()),
                                        shape,
                                    );
                                }
                            }
                        }
                    }
                    ast::ItemKind::Import(_)
                    | ast::ItemKind::TypeAlias(_)
                    | ast::ItemKind::Const(_)
                    | ast::ItemKind::Extern { .. }
                    | ast::ItemKind::Meta(_) => {}
                }
            }
        }

        index
    }
}

fn ty_is_ref(ty: &ast::TypeRef) -> bool {
    match &ty.kind {
        ast::TypeKind::Ref { .. } => true,
        ast::TypeKind::Group(inner) | ast::TypeKind::Relaxed(inner) => ty_is_ref(inner),
        ast::TypeKind::Named { .. }
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn generic_args_contain_dyn_callable(args: &[ast::GenericArg]) -> bool {
    args.iter().any(|a| match a {
        ast::GenericArg::Type(t) => ty_dyn_callable_shape(t) != DynCallableShape::None,
        ast::GenericArg::AssociatedBinding(b) => match &b.kind {
            ast::DynBindingKind::Type { value, .. } => {
                ty_dyn_callable_shape(value) != DynCallableShape::None
            }
            ast::DynBindingKind::Constant { ty, .. } => {
                ty_dyn_callable_shape(ty) != DynCallableShape::None
            }
            ast::DynBindingKind::Method { .. } => false,
        },
        ast::GenericArg::Scope(_) | ast::GenericArg::Const(_) => false,
    })
}

fn ty_dyn_callable_shape(ty: &ast::TypeRef) -> DynCallableShape {
    match &ty.kind {
        ast::TypeKind::Dyn { path, args, .. } => {
            if matches!(path.as_slice(), [s] if matches!(s.as_str(), "Fn^" | "Fn~" | "Fn")) {
                DynCallableShape::Direct
            } else if generic_args_contain_dyn_callable(args) {
                DynCallableShape::Container
            } else {
                DynCallableShape::None
            }
        }
        ast::TypeKind::Ref { ty: inner, .. }
        | ast::TypeKind::ScopePtr { ty: inner, .. }
        | ast::TypeKind::RawPtr { ty: inner, .. }
        | ast::TypeKind::Group(inner)
        | ast::TypeKind::Relaxed(inner) => ty_dyn_callable_shape(inner),
        ast::TypeKind::Optional { ty: inner } | ast::TypeKind::Array { element: inner, .. } => {
            if ty_dyn_callable_shape(inner) != DynCallableShape::None {
                DynCallableShape::Container
            } else {
                DynCallableShape::None
            }
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            if ty_dyn_callable_shape(ok) != DynCallableShape::None
                || ty_dyn_callable_shape(err) != DynCallableShape::None
            {
                DynCallableShape::Container
            } else {
                DynCallableShape::None
            }
        }
        ast::TypeKind::Tuple(elems) | ast::TypeKind::Union(elems) => {
            if elems
                .iter()
                .any(|e| ty_dyn_callable_shape(e) != DynCallableShape::None)
            {
                DynCallableShape::Container
            } else {
                DynCallableShape::None
            }
        }
        ast::TypeKind::Named { path, args } => {
            if path.last().map(String::as_str) == Some("Box")
                && let Some(ast::GenericArg::Type(inner)) = args.first()
            {
                return ty_dyn_callable_shape(inner);
            }
            if generic_args_contain_dyn_callable(args) {
                DynCallableShape::Container
            } else {
                DynCallableShape::None
            }
        }
        ast::TypeKind::Callable { .. }
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => DynCallableShape::None,
    }
}

struct ClosureRegistry<'a> {
    closure_expr_to_node: HashMap<usize, usize>,
    nodes: Vec<NodeCallInfo<'a>>,
}

fn collect_ast_fn_calls<'a>(
    fn_node_idx: usize,
    mod_idx: usize,
    f: &'a ast::Function,
    owner: Option<TypeOrigin<'a>>,
    impl_target: Option<&'a ast::TypeRef>,
    index: &ProgramIndex<'a>,
    reg: &mut ClosureRegistry<'a>,
) {
    let mut var_types: HashMap<&'a str, TypeOrigin<'a>> = HashMap::new();
    let mut borrowed_vars: HashSet<&'a str> = HashSet::new();
    let mut var_dyn_shapes: HashMap<&'a str, DynCallableShape> = HashMap::new();
    let var_closures: HashMap<&'a str, Vec<usize>> = HashMap::new();
    let mut param_indices: HashMap<&'a str, Vec<(usize, usize)>> = HashMap::new();
    let mut generic_trait_bounds: HashMap<&'a str, Vec<TypeOrigin<'a>>> = HashMap::new();
    let mut generic_has_close_bound: HashSet<&'a str> = HashSet::new();

    for gp in &f.generics {
        if let ast::GenericParamKind::Type(bounds) = &gp.kind {
            let mut borigins = Vec::new();
            for b in bounds {
                if index.is_std_iter_close_trait(mod_idx, b) {
                    generic_has_close_bound.insert(gp.name.as_str());
                }
                if let Some(orig) = index.resolve_type_ref(mod_idx, b, owner) {
                    borigins.push(orig);
                }
            }
            if !borigins.is_empty() {
                generic_trait_bounds.insert(gp.name.as_str(), borigins);
            }
        }
    }
    for clause in &f.where_clause {
        if let ast::BoundSubject::Type(tref) = &clause.subject
            && let Some(tname) = extract_type_tail(tref)
        {
            for b in &clause.bounds {
                if index.is_std_iter_close_trait(mod_idx, b) {
                    generic_has_close_bound.insert(tname);
                }
                if let Some(borig) = index.resolve_type_ref(mod_idx, b, owner) {
                    generic_trait_bounds.entry(tname).or_default().push(borig);
                }
            }
        }
    }
    // Implied bounds (`spec/traits.md §4`): nominal ADT headers in params, return, and impl target.
    if let Some(target_ty) = impl_target {
        index.collect_implied_ast_bounds_from_ty(
            mod_idx,
            target_ty,
            owner,
            &mut generic_trait_bounds,
            &mut generic_has_close_bound,
            0,
        );
    }
    for p in &f.params {
        index.collect_implied_ast_bounds_from_ty(
            mod_idx,
            &p.ty,
            owner,
            &mut generic_trait_bounds,
            &mut generic_has_close_bound,
            0,
        );
    }
    if let Some(rt) = &f.return_type {
        index.collect_implied_ast_bounds_from_ty(
            mod_idx,
            rt,
            owner,
            &mut generic_trait_bounds,
            &mut generic_has_close_bound,
            0,
        );
    }
    if let Some(o) = owner {
        var_types.insert("self", o);
    }
    for (pidx, p) in f.params.iter().enumerate() {
        param_indices.insert(p.name.as_str(), vec![(fn_node_idx, pidx)]);
        if ty_is_ref(&p.ty) {
            borrowed_vars.insert(p.name.as_str());
        }
        let shape = ty_dyn_callable_shape(&p.ty);
        if shape != DynCallableShape::None {
            var_dyn_shapes.insert(p.name.as_str(), shape);
        }
        if let Some(orig) = index.resolve_type_ref(mod_idx, &p.ty, owner) {
            var_types.insert(p.name.as_str(), orig);
        }
    }

    let enclosing_fn_with_sync = fn_has_with_sync(f);
    let info = NodeCallInfo {
        enclosing_fn_with_sync,
        direct_suspend: false,
        direct_serial: false,
        calls: Vec::new(),
        direct_invoked_params: Vec::new(),
        direct_param_methods: Vec::new(),
    };
    let mut w = CallWalker {
        mod_idx,
        enclosing_fn_with_sync,
        index,
        reg,
        var_types,
        borrowed_vars,
        var_dyn_shapes,
        var_closures,
        param_indices,
        expr_param_indices: HashMap::new(),
        expr_closures: HashMap::new(),
        expr_dyn_shapes: HashMap::new(),
        block_decls: Vec::new(),
        pending_outer_assigns: Vec::new(),
        undo: Vec::new(),
        generic_trait_bounds: &generic_trait_bounds,
        generic_has_close_bound: &generic_has_close_bound,
        owner,
        info,
    };
    match &f.body {
        ast::FunctionBody::Block(b) => w.walk_block(b),
        ast::FunctionBody::Expression(e) => w.walk_expr(e),
        ast::FunctionBody::Declaration => {}
    }
    let finished = w.info;
    reg.nodes[fn_node_idx] = finished;
}

enum EnvUndo<'a> {
    VarType(&'a str, Option<TypeOrigin<'a>>),
    Borrowed(&'a str, bool),
    DynShape(&'a str, Option<DynCallableShape>),
    VarClosure(&'a str, Option<Vec<usize>>),
    ParamIndices(&'a str, Option<Vec<(usize, usize)>>),
}

type OuterAssignRecord<'a> = (&'a str, Vec<(usize, usize)>, Vec<usize>, DynCallableShape);

struct CallWalker<'a, 'b> {
    mod_idx: usize,
    enclosing_fn_with_sync: bool,
    index: &'b ProgramIndex<'a>,
    reg: &'b mut ClosureRegistry<'a>,
    var_types: HashMap<&'a str, TypeOrigin<'a>>,
    borrowed_vars: HashSet<&'a str>,
    var_dyn_shapes: HashMap<&'a str, DynCallableShape>,
    var_closures: HashMap<&'a str, Vec<usize>>,
    param_indices: HashMap<&'a str, Vec<(usize, usize)>>,
    expr_param_indices: HashMap<usize, Vec<(usize, usize)>>,
    expr_closures: HashMap<usize, Vec<usize>>,
    expr_dyn_shapes: HashMap<usize, DynCallableShape>,
    block_decls: Vec<HashSet<&'a str>>,
    pending_outer_assigns: Vec<Vec<OuterAssignRecord<'a>>>,
    undo: Vec<EnvUndo<'a>>,
    generic_trait_bounds: &'b HashMap<&'a str, Vec<TypeOrigin<'a>>>,
    generic_has_close_bound: &'b HashSet<&'a str>,
    owner: Option<TypeOrigin<'a>>,
    info: NodeCallInfo<'a>,
}

impl<'a> CallWalker<'a, '_> {
    fn merge_params(dst: &mut Vec<(usize, usize)>, src: Vec<(usize, usize)>) {
        for p in src {
            if !dst.contains(&p) {
                dst.push(p);
            }
        }
    }

    fn merge_closures(dst: &mut Vec<usize>, src: Vec<usize>) {
        for c in src {
            if !dst.contains(&c) {
                dst.push(c);
            }
        }
    }

    fn record_expr_sources(
        &mut self,
        e: &'a ast::Expr,
        params: Vec<(usize, usize)>,
        cls: Vec<usize>,
        dyn_shape: DynCallableShape,
    ) {
        let key = e as *const ast::Expr as usize;
        if params.is_empty() {
            self.expr_param_indices.remove(&key);
        } else {
            self.expr_param_indices.insert(key, params);
        }
        if cls.is_empty() {
            self.expr_closures.remove(&key);
        } else {
            self.expr_closures.insert(key, cls);
        }
        if dyn_shape == DynCallableShape::None {
            self.expr_dyn_shapes.remove(&key);
        } else {
            self.expr_dyn_shapes.insert(key, dyn_shape);
        }
    }

    fn walk_scoped<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.undo.len();
        self.block_decls.push(HashSet::new());
        self.pending_outer_assigns.push(Vec::new());
        let res = f(self);
        let _ = self.block_decls.pop();
        let outer_assigns = self.pending_outer_assigns.pop().unwrap_or_default();
        self.rollback(mark);
        for (name, owners, cls, dyn_shape) in outer_assigns {
            self.push_param_indices(name, owners.clone());
            self.push_var_closures(name, cls.clone());
            self.join_dyn_shape(name, dyn_shape);
            if let Some(enclosing_decls) = self.block_decls.last()
                && !enclosing_decls.contains(name)
                && let Some(enclosing_assigns) = self.pending_outer_assigns.last_mut()
            {
                enclosing_assigns.push((name, owners, cls, dyn_shape));
            }
        }
        res
    }

    fn bind_local_name(
        &mut self,
        name: &'a str,
        orig: Option<TypeOrigin<'a>>,
        borrowed: bool,
        params: Vec<(usize, usize)>,
        cls: Vec<usize>,
        dyn_shape: DynCallableShape,
    ) {
        if let Some(decls) = self.block_decls.last_mut() {
            decls.insert(name);
        }
        self.set_var_type(name, orig);
        self.set_borrowed(name, borrowed);
        self.set_dyn_shape(name, dyn_shape);
        self.set_param_indices(name, params);
        self.set_var_closures(name, cls);
    }

    fn bind_pattern(
        &mut self,
        pat: &'a ast::Pattern,
        scrutinee_params: &[(usize, usize)],
        scrutinee_cls: &[usize],
        scrutinee_dyn: DynCallableShape,
    ) {
        match &pat.kind {
            ast::PatternKind::Name(n) => {
                if n != "None" && n != "Some" {
                    self.bind_local_name(
                        n.as_str(),
                        None,
                        false,
                        scrutinee_params.to_vec(),
                        scrutinee_cls.to_vec(),
                        scrutinee_dyn,
                    );
                }
            }
            ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
            ast::PatternKind::BindRef { pattern, .. } | ast::PatternKind::Deref { pattern, .. } => {
                self.bind_pattern(pattern, scrutinee_params, scrutinee_cls, scrutinee_dyn);
            }
            ast::PatternKind::BindSome { pattern } => {
                self.bind_pattern(
                    pattern,
                    scrutinee_params,
                    scrutinee_cls,
                    scrutinee_dyn.unwrap_container(),
                );
            }
            ast::PatternKind::ErrorArm { is_error, pattern } => {
                if *is_error {
                    self.bind_pattern(pattern, &[], &[], DynCallableShape::None);
                } else {
                    self.bind_pattern(
                        pattern,
                        scrutinee_params,
                        scrutinee_cls,
                        scrutinee_dyn.unwrap_container(),
                    );
                }
            }
            ast::PatternKind::Tuple(items)
            | ast::PatternKind::Constructor {
                arguments: items, ..
            } => {
                let inner_dyn = scrutinee_dyn.unwrap_container();
                for p in items {
                    self.bind_pattern(p, &[], &[], inner_dyn);
                }
            }
            ast::PatternKind::RecordConstructor { path, fields, .. } => {
                let resolved_struct = self.index.resolve_path(self.mod_idx, path, self.owner);
                for f in fields {
                    let fshape = match resolved_struct {
                        Some(TypeOrigin::Local { mod_idx, name }) => self
                            .index
                            .field_dyn_callable
                            .get(&(mod_idx, name, f.name.as_str()))
                            .copied()
                            .unwrap_or_else(|| scrutinee_dyn.unwrap_container()),
                        _ => scrutinee_dyn.unwrap_container(),
                    };
                    self.bind_pattern(&f.pattern, &[], &[], fshape);
                }
            }
        }
    }

    fn set_var_type(&mut self, name: &'a str, val: Option<TypeOrigin<'a>>) {
        let prev = match val {
            Some(v) => self.var_types.insert(name, v),
            None => self.var_types.remove(name),
        };
        self.undo.push(EnvUndo::VarType(name, prev));
    }

    fn set_borrowed(&mut self, name: &'a str, borrowed: bool) {
        let prev = if borrowed {
            !self.borrowed_vars.insert(name)
        } else {
            self.borrowed_vars.remove(name)
        };
        if prev != borrowed {
            self.undo.push(EnvUndo::Borrowed(name, prev));
        }
    }

    fn set_dyn_shape(&mut self, name: &'a str, shape: DynCallableShape) {
        let prev = if shape == DynCallableShape::None {
            self.var_dyn_shapes.remove(name)
        } else {
            self.var_dyn_shapes.insert(name, shape)
        };
        if prev != (shape != DynCallableShape::None).then_some(shape) {
            self.undo.push(EnvUndo::DynShape(name, prev));
        }
    }

    fn join_dyn_shape(&mut self, name: &'a str, shape: DynCallableShape) {
        if shape == DynCallableShape::None {
            return;
        }
        let cur = self
            .var_dyn_shapes
            .get(name)
            .copied()
            .unwrap_or(DynCallableShape::None);
        let next = cur.join(shape);
        if next != cur {
            self.set_dyn_shape(name, next);
        }
    }

    fn expr_dyn_shape(&self, expr: &'a ast::Expr) -> DynCallableShape {
        let key = expr as *const ast::Expr as usize;
        if let Some(&cached) = self.expr_dyn_shapes.get(&key) {
            return cached;
        }
        match &expr.kind {
            ast::ExprKind::Name(n) => self
                .var_dyn_shapes
                .get(n.as_str())
                .copied()
                .unwrap_or(DynCallableShape::None),
            ast::ExprKind::Group(inner)
            | ast::ExprKind::Borrow { expr: inner, .. }
            | ast::ExprKind::Deref { expr: inner }
            | ast::ExprKind::NumericCast { expr: inner, .. }
            | ast::ExprKind::Place { expr: inner, .. } => self.expr_dyn_shape(inner),
            ast::ExprKind::Propagate { expr: inner }
            | ast::ExprKind::Index { object: inner, .. } => {
                self.expr_dyn_shape(inner).unwrap_container()
            }
            ast::ExprKind::Member { object, member } => match member {
                ast::MemberName::Name(m) | ast::MemberName::Constrained { name: m, .. } => {
                    if let Some(TypeOrigin::Local { mod_idx, name }) = self.expr_origin(object) {
                        self.index
                            .field_dyn_callable
                            .get(&(mod_idx, name, m.as_str()))
                            .copied()
                            .unwrap_or(DynCallableShape::None)
                    } else {
                        DynCallableShape::None
                    }
                }
                ast::MemberName::TupleIndex(_) => self.expr_dyn_shape(object).unwrap_container(),
            },
            ast::ExprKind::Ascribed { value, ty } => {
                ty_dyn_callable_shape(ty).join(self.expr_dyn_shape(value))
            }
            ast::ExprKind::If {
                then_body,
                else_body,
                ..
            } => {
                let then_shape = then_body
                    .tail
                    .as_deref()
                    .map_or(DynCallableShape::None, |t| self.expr_dyn_shape(t));
                let else_shape = else_body
                    .as_deref()
                    .map_or(DynCallableShape::None, |eb| self.expr_dyn_shape(eb));
                then_shape.join(else_shape)
            }
            ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            } => self
                .expr_dyn_shape(left)
                .unwrap_container()
                .join(self.expr_dyn_shape(right)),
            ast::ExprKind::Match { arms, .. } => {
                arms.iter().fold(DynCallableShape::None, |acc, arm| {
                    acc.join(self.expr_dyn_shape(&arm.body))
                })
            }
            ast::ExprKind::Call { callee, arguments } => {
                let mut unwrapped = callee.as_ref();
                while let ast::ExprKind::TypeApply { callee: inner, .. }
                | ast::ExprKind::Group(inner) = &unwrapped.kind
                {
                    unwrapped = inner.as_ref();
                }
                if let ast::ExprKind::Name(n) = &unwrapped.kind {
                    self.index
                        .fn_return_dyn_shape
                        .get(&(self.mod_idx, None, n.as_str()))
                        .copied()
                        .unwrap_or(DynCallableShape::None)
                } else if let ast::ExprKind::Member {
                    object,
                    member: ast::MemberName::Name(m),
                } = &unwrapped.kind
                {
                    if let Some(TypeOrigin::Local { mod_idx, name }) = self.expr_origin(object)
                        && let Some(&shape) =
                            self.index
                                .fn_return_dyn_shape
                                .get(&(mod_idx, Some(name), m.as_str()))
                    {
                        return shape;
                    }
                    let obj_shape = self.expr_dyn_shape(object);
                    if obj_shape != DynCallableShape::None {
                        match m.as_str() {
                            "pop" | "get" | "first" | "last" | "remove" | "next" => {
                                return DynCallableShape::Container;
                            }
                            "unwrap" | "expect" => {
                                return obj_shape.unwrap_container();
                            }
                            _ => {}
                        }
                    }
                    if arguments
                        .iter()
                        .any(|a| self.expr_dyn_shape(&a.value) != DynCallableShape::None)
                    {
                        DynCallableShape::Container
                    } else {
                        DynCallableShape::None
                    }
                } else {
                    DynCallableShape::None
                }
            }
            ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
                if xs
                    .iter()
                    .any(|x| self.expr_dyn_shape(x) != DynCallableShape::None)
                {
                    DynCallableShape::Container
                } else {
                    DynCallableShape::None
                }
            }
            ast::ExprKind::ArrayRepeat { value, .. } => {
                if self.expr_dyn_shape(value) != DynCallableShape::None {
                    DynCallableShape::Container
                } else {
                    DynCallableShape::None
                }
            }
            ast::ExprKind::Record { fields, .. } => {
                if fields.iter().any(|f| {
                    f.value
                        .as_ref()
                        .is_some_and(|v| self.expr_dyn_shape(v) != DynCallableShape::None)
                }) {
                    DynCallableShape::Container
                } else {
                    DynCallableShape::None
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => DynCallableShape::None,
        }
    }

    fn set_var_closures(&mut self, name: &'a str, cls: Vec<usize>) {
        let prev = if cls.is_empty() {
            self.var_closures.remove(name)
        } else {
            self.var_closures.insert(name, cls)
        };
        self.undo.push(EnvUndo::VarClosure(name, prev));
    }

    fn push_var_closures(&mut self, name: &'a str, cls: Vec<usize>) {
        if cls.is_empty() {
            return;
        }
        let prev = self.var_closures.get(name).cloned();
        let entry = self.var_closures.entry(name).or_default();
        let mut changed = false;
        for c in cls {
            if !entry.contains(&c) {
                entry.push(c);
                changed = true;
            }
        }
        if changed {
            self.undo.push(EnvUndo::VarClosure(name, prev));
        }
    }

    fn set_param_indices(&mut self, name: &'a str, val: Vec<(usize, usize)>) {
        let prev = if val.is_empty() {
            self.param_indices.remove(name)
        } else {
            self.param_indices.insert(name, val)
        };
        self.undo.push(EnvUndo::ParamIndices(name, prev));
    }

    fn push_param_indices(&mut self, name: &'a str, vals: Vec<(usize, usize)>) {
        if vals.is_empty() {
            return;
        }
        let prev = self.param_indices.get(name).cloned();
        let entry = self.param_indices.entry(name).or_default();
        let mut changed = false;
        for v in vals {
            if !entry.contains(&v) {
                entry.push(v);
                changed = true;
            }
        }
        if changed {
            self.undo.push(EnvUndo::ParamIndices(name, prev));
        }
    }

    fn rollback(&mut self, mark: usize) {
        while self.undo.len() > mark {
            match self.undo.pop().unwrap() {
                EnvUndo::VarType(k, Some(v)) => {
                    self.var_types.insert(k, v);
                }
                EnvUndo::VarType(k, None) => {
                    self.var_types.remove(k);
                }
                EnvUndo::Borrowed(k, true) => {
                    self.borrowed_vars.insert(k);
                }
                EnvUndo::Borrowed(k, false) => {
                    self.borrowed_vars.remove(k);
                }
                EnvUndo::DynShape(k, Some(v)) => {
                    self.var_dyn_shapes.insert(k, v);
                }
                EnvUndo::DynShape(k, None) => {
                    self.var_dyn_shapes.remove(k);
                }
                EnvUndo::VarClosure(k, Some(v)) => {
                    self.var_closures.insert(k, v);
                }
                EnvUndo::VarClosure(k, None) => {
                    self.var_closures.remove(k);
                }
                EnvUndo::ParamIndices(k, Some(v)) => {
                    self.param_indices.insert(k, v);
                }
                EnvUndo::ParamIndices(k, None) => {
                    self.param_indices.remove(k);
                }
            }
        }
    }

    fn register_closure(&mut self, expr: &'a ast::Expr) -> usize {
        let key = expr as *const ast::Expr as usize;
        if let Some(&existing) = self.reg.closure_expr_to_node.get(&key) {
            return existing;
        }
        let cl_id = self.reg.nodes.len();
        self.reg.nodes.push(NodeCallInfo {
            enclosing_fn_with_sync: self.enclosing_fn_with_sync,
            direct_suspend: false,
            direct_serial: false,
            calls: Vec::new(),
            direct_invoked_params: Vec::new(),
            direct_param_methods: Vec::new(),
        });
        self.reg.closure_expr_to_node.insert(key, cl_id);

        let ast::ExprKind::Closure { params, body, .. } = &expr.kind else {
            return cl_id;
        };
        // Save/restore lexical environment via O(local_mutations) undo-log stack
        // instead of cloning all 4 environment maps per closure (strict O(AST)).
        let mark = self.undo.len();
        let saved_decls = std::mem::take(&mut self.block_decls);
        let saved_assigns = std::mem::take(&mut self.pending_outer_assigns);
        for (pidx, p) in params.iter().enumerate() {
            let pname = p.name.as_str();
            self.set_param_indices(pname, vec![(cl_id, pidx)]);
            self.set_var_closures(pname, Vec::new());
            if let Some(tref) = &p.ty {
                self.set_borrowed(pname, ty_is_ref(tref));
                self.set_dyn_shape(pname, ty_dyn_callable_shape(tref));
                let orig = self.index.resolve_type_ref(self.mod_idx, tref, self.owner);
                self.set_var_type(pname, orig);
            } else {
                self.set_borrowed(pname, false);
                self.set_dyn_shape(pname, DynCallableShape::None);
                self.set_var_type(pname, None);
            }
        }
        let saved_info = std::mem::replace(
            &mut self.info,
            NodeCallInfo {
                enclosing_fn_with_sync: self.enclosing_fn_with_sync,
                direct_suspend: false,
                direct_serial: false,
                calls: Vec::new(),
                direct_invoked_params: Vec::new(),
                direct_param_methods: Vec::new(),
            },
        );
        self.walk_expr(body);
        let cl_info = std::mem::replace(&mut self.info, saved_info);
        self.block_decls = saved_decls;
        self.pending_outer_assigns = saved_assigns;
        self.rollback(mark);
        self.reg.nodes[cl_id] = cl_info;
        cl_id
    }

    fn base_param_indices(&self, e: &'a ast::Expr) -> Vec<(usize, usize)> {
        let key = e as *const ast::Expr as usize;
        if let Some(cached) = self.expr_param_indices.get(&key) {
            return cached.clone();
        }
        match &e.kind {
            ast::ExprKind::Name(n) => self
                .param_indices
                .get(n.as_str())
                .cloned()
                .unwrap_or_default(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::NumericCast { expr: x, .. }
            | ast::ExprKind::Ascribed { value: x, .. } => self.base_param_indices(x),
            ast::ExprKind::If {
                then_body,
                else_body,
                ..
            } => {
                let mut out = then_body
                    .tail
                    .as_deref()
                    .map(|t| self.base_param_indices(t))
                    .unwrap_or_default();
                if let Some(eb) = else_body {
                    Self::merge_params(&mut out, self.base_param_indices(eb));
                }
                out
            }
            ast::ExprKind::Coalesce {
                expr: then_value,
                else_expr: else_value,
            } => {
                let mut out = self.base_param_indices(then_value);
                Self::merge_params(&mut out, self.base_param_indices(else_value));
                out
            }
            ast::ExprKind::Match { arms, .. } => {
                let mut out = Vec::new();
                for arm in arms {
                    Self::merge_params(&mut out, self.base_param_indices(&arm.body));
                }
                out
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => Vec::new(),
        }
    }

    fn resolve_static_type_expr(&self, e: &'a ast::Expr) -> Option<TypeOrigin<'a>> {
        let unwrapped = if let ast::ExprKind::TypeApply { callee, .. } = &e.kind {
            callee.as_ref()
        } else {
            e
        };
        match &unwrapped.kind {
            ast::ExprKind::Name(n) => {
                if self.var_types.contains_key(n.as_str()) {
                    return None;
                }
                if n == "Task" && !self.index.defined_types[self.mod_idx].contains("Task") {
                    return Some(TypeOrigin::BuiltinTask);
                }
                if self.index.defined_types[self.mod_idx].contains(n.as_str()) {
                    return Some(TypeOrigin::Local {
                        mod_idx: self.mod_idx,
                        name: n.as_str(),
                    });
                }
                None
            }
            ast::ExprKind::Member {
                object,
                member: ast::MemberName::Name(tname),
            } => {
                if let ast::ExprKind::Name(alias) = &object.kind
                    && !self.var_types.contains_key(alias.as_str())
                    && let Some(&target) =
                        self.index.import_aliases[self.mod_idx].get(alias.as_str())
                {
                    return match target {
                        Some(target_m) => Some(TypeOrigin::Local {
                            mod_idx: target_m,
                            name: tname.as_str(),
                        }),
                        None => Some(TypeOrigin::ExternalModule),
                    };
                }
                None
            }
            ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Group(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    fn expr_origin(&self, e: &'a ast::Expr) -> Option<TypeOrigin<'a>> {
        match &e.kind {
            ast::ExprKind::Go { .. } => Some(TypeOrigin::BuiltinTask),
            ast::ExprKind::Name(n) => self.var_types.get(n.as_str()).copied(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::NumericCast { expr: x, .. }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x } => self.expr_origin(x),
            ast::ExprKind::Ascribed { ty, .. } => {
                self.index.resolve_type_ref(self.mod_idx, ty, self.owner)
            }
            ast::ExprKind::Record { ty: Some(t), .. } => self.resolve_static_type_expr(t),
            ast::ExprKind::Member {
                object,
                member: ast::MemberName::Name(field),
            } => {
                let base = self.expr_origin(object)?;
                match base {
                    TypeOrigin::Local { mod_idx, name } => self
                        .index
                        .field_types
                        .get(&(mod_idx, name, field.as_str()))
                        .copied(),
                    TypeOrigin::BuiltinTask | TypeOrigin::ExternalModule => None,
                }
            }
            ast::ExprKind::Call { callee, .. } => {
                let unwrapped = if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee.kind
                {
                    inner.as_ref()
                } else {
                    callee.as_ref()
                };
                match &unwrapped.kind {
                    ast::ExprKind::Name(n) => self
                        .index
                        .fn_return_types
                        .get(&(self.mod_idx, None, n.as_str()))
                        .copied(),
                    ast::ExprKind::Member {
                        object,
                        member: ast::MemberName::Name(m),
                    } => {
                        if let ast::ExprKind::Name(alias) = &object.kind
                            && !self.var_types.contains_key(alias.as_str())
                            && let Some(&target) =
                                self.index.import_aliases[self.mod_idx].get(alias.as_str())
                        {
                            return match target {
                                Some(tm) => self
                                    .index
                                    .fn_return_types
                                    .get(&(tm, None, m.as_str()))
                                    .copied(),
                                None => Some(TypeOrigin::ExternalModule),
                            };
                        }
                        if let Some(orig) = self
                            .expr_origin(object)
                            .or_else(|| self.resolve_static_type_expr(object))
                        {
                            return match orig {
                                TypeOrigin::Local { mod_idx, name } => self
                                    .index
                                    .fn_return_types
                                    .get(&(mod_idx, Some(name), m.as_str()))
                                    .copied(),
                                TypeOrigin::ExternalModule => Some(TypeOrigin::ExternalModule),
                                TypeOrigin::BuiltinTask => None,
                            };
                        }
                        None
                    }
                    ast::ExprKind::Ascribed { .. }
                    | ast::ExprKind::Literal(_)
                    | ast::ExprKind::ReceiverMember(_)
                    | ast::ExprKind::Group(_)
                    | ast::ExprKind::Not { .. }
                    | ast::ExprKind::Neg { .. }
                    | ast::ExprKind::Borrow { .. }
                    | ast::ExprKind::Deref { .. }
                    | ast::ExprKind::NumericCast { .. }
                    | ast::ExprKind::Place { .. }
                    | ast::ExprKind::AddrOf { .. }
                    | ast::ExprKind::Propagate { .. }
                    | ast::ExprKind::Binary { .. }
                    | ast::ExprKind::Xor { .. }
                    | ast::ExprKind::Coalesce { .. }
                    | ast::ExprKind::Pipeline { .. }
                    | ast::ExprKind::Index { .. }
                    | ast::ExprKind::Slice { .. }
                    | ast::ExprKind::Call { .. }
                    | ast::ExprKind::TypeApply { .. }
                    | ast::ExprKind::Member { .. }
                    | ast::ExprKind::OptionalChain { .. }
                    | ast::ExprKind::If { .. }
                    | ast::ExprKind::Match { .. }
                    | ast::ExprKind::Select { .. }
                    | ast::ExprKind::Go { .. }
                    | ast::ExprKind::Closure { .. }
                    | ast::ExprKind::Tuple(_)
                    | ast::ExprKind::Array(_)
                    | ast::ExprKind::ArrayRepeat { .. }
                    | ast::ExprKind::Record { .. }
                    | ast::ExprKind::Merge { .. }
                    | ast::ExprKind::SyncBlock { .. }
                    | ast::ExprKind::SerialBlock { .. }
                    | ast::ExprKind::Block { .. }
                    | ast::ExprKind::While { .. }
                    | ast::ExprKind::For { .. }
                    | ast::ExprKind::Loop { .. }
                    | ast::ExprKind::Unsafe(_)
                    | ast::ExprKind::Return(_)
                    | ast::ExprKind::Break { .. }
                    | ast::ExprKind::Continue(_)
                    | ast::ExprKind::MetaEval(_)
                    | ast::ExprKind::MetaSplice(_)
                    | ast::ExprKind::MetaBlock { .. }
                    | ast::ExprKind::Quote { .. }
                    | ast::ExprKind::SyntaxExt { .. } => None,
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { ty: None, .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    fn push_call(
        &mut self,
        target: AstCallTarget<'a>,
        forwarded_params: Vec<(usize, (usize, usize))>,
        closure_args: Vec<(usize, usize)>,
    ) {
        self.info.calls.push(RecordedCall {
            target,
            forwarded_params,
            closure_args,
        });
    }

    fn record_origin_method_call(
        &mut self,
        origin: TypeOrigin<'a>,
        method: &'a str,
        forwarded_params: Vec<(usize, (usize, usize))>,
        closure_args: Vec<(usize, usize)>,
    ) {
        match origin {
            TypeOrigin::BuiltinTask => {
                // Built-in `Task<T>` handle: `.wait()` and `.cancel()` suspend; `.is_ready()` does not.
                if matches!(method, "wait" | "cancel") {
                    self.info.direct_suspend = true;
                }
            }
            TypeOrigin::ExternalModule => {
                self.push_call(
                    AstCallTarget::ExternalUnloaded,
                    forwarded_params,
                    closure_args,
                );
            }
            TypeOrigin::Local { mod_idx, name } => {
                if mod_idx == self.mod_idx
                    && let Some(bounds) = self.generic_trait_bounds.get(name)
                {
                    for &tr in bounds {
                        match tr {
                            TypeOrigin::Local {
                                mod_idx: tr_m,
                                name: tr_name,
                            } => {
                                self.push_call(
                                    AstCallTarget::Qualified {
                                        mod_idx: tr_m,
                                        owner: tr_name,
                                        method,
                                    },
                                    forwarded_params.clone(),
                                    closure_args.clone(),
                                );
                            }
                            TypeOrigin::ExternalModule => {
                                self.push_call(
                                    AstCallTarget::ExternalUnloaded,
                                    forwarded_params.clone(),
                                    closure_args.clone(),
                                );
                            }
                            TypeOrigin::BuiltinTask => {}
                        }
                    }
                } else {
                    self.push_call(
                        AstCallTarget::Qualified {
                            mod_idx,
                            owner: name,
                            method,
                        },
                        forwarded_params,
                        closure_args,
                    );
                }
            }
        }
    }

    fn record_member_call(
        &mut self,
        obj: &'a ast::Expr,
        method: &'a str,
        arguments: &[&'a ast::Expr],
    ) {
        // 1. Module-qualified free function call `mod_alias.func(args...)` (arg_offset = 0).
        if let ast::ExprKind::Name(alias) = &obj.kind
            && !self.var_types.contains_key(alias.as_str())
            && let Some(&target) = self.index.import_aliases[self.mod_idx].get(alias.as_str())
        {
            let meta = self.collect_arg_meta_exprs(arguments, 0);
            match target {
                Some(target_m) => {
                    self.push_call(
                        AstCallTarget::Free {
                            mod_idx: target_m,
                            name: method,
                        },
                        meta.forwarded,
                        meta.closures,
                    );
                }
                None => {
                    self.push_call(
                        AstCallTarget::ExternalUnloaded,
                        meta.forwarded,
                        meta.closures,
                    );
                }
            }
            return;
        }

        // 2. Associated function call `Type.method(args...)` or `mod_alias.Type.method(args...)`.
        if let Some(static_orig) = self.resolve_static_type_expr(obj) {
            let meta = self.collect_arg_meta_exprs(arguments, 0);
            self.record_origin_method_call(static_orig, method, meta.forwarded, meta.closures);
            return;
        }

        // 3. Instance method call `receiver.method(args...)` (arg_offset = 1 for `self`).
        let mut meta = self.collect_arg_meta_exprs(arguments, 1);
        for owner_param in self.base_param_indices(obj) {
            self.info.direct_param_methods.push((owner_param, method));
            meta.forwarded.push((0, owner_param));
        }
        if let Some(orig) = self.expr_origin(obj) {
            self.record_origin_method_call(orig, method, meta.forwarded, meta.closures);
        } else {
            self.push_call(
                AstCallTarget::UnresolvedMethod {
                    mod_idx: self.mod_idx,
                    method,
                },
                meta.forwarded,
                meta.closures,
            );
        }
    }

    fn record_for_method_call(&mut self, iterable: &'a ast::Expr, method: &'a str) {
        let mut forwarded = Vec::new();
        for owner_param in self.base_param_indices(iterable) {
            self.info.direct_param_methods.push((owner_param, method));
            forwarded.push((0, owner_param));
        }
        if let Some(orig) = self.expr_origin(iterable) {
            self.record_origin_method_call(orig, method, forwarded, Vec::new());
        } else {
            self.push_call(
                AstCallTarget::UnresolvedMethod {
                    mod_idx: self.mod_idx,
                    method,
                },
                forwarded,
                Vec::new(),
            );
        }
    }

    /// Records the implicit `std.iter.Close::close(self)` call for an owned `for`
    /// loop (`spec/async.md §8`). Inherent `fn close(self)` methods without
    /// `impl std.iter.Close` are never automatically invoked and must NOT be recorded.
    fn record_for_close_call(&mut self, iterable: &'a ast::Expr) {
        for owner_param in self.base_param_indices(iterable) {
            self.info.direct_param_methods.push((owner_param, "close"));
        }
        if let Some(orig) = self.expr_origin(iterable) {
            match orig {
                TypeOrigin::BuiltinTask => {}
                TypeOrigin::ExternalModule => {
                    self.push_call(AstCallTarget::ExternalUnloaded, Vec::new(), Vec::new());
                }
                TypeOrigin::Local { mod_idx, name } => {
                    if mod_idx == self.mod_idx && self.generic_trait_bounds.contains_key(name) {
                        if self.generic_has_close_bound.contains(name) {
                            if let Some(iter_mod) = self.index.std_iter_mod {
                                self.push_call(
                                    AstCallTarget::Qualified {
                                        mod_idx: iter_mod,
                                        owner: "Close",
                                        method: "close",
                                    },
                                    Vec::new(),
                                    Vec::new(),
                                );
                            } else {
                                self.push_call(
                                    AstCallTarget::ExternalUnloaded,
                                    Vec::new(),
                                    Vec::new(),
                                );
                            }
                        }
                    } else {
                        self.push_call(
                            AstCallTarget::StdIterClose {
                                mod_idx,
                                owner: name,
                            },
                            Vec::new(),
                            Vec::new(),
                        );
                    }
                }
            }
        } else {
            self.push_call(
                AstCallTarget::UnresolvedStdIterClose {
                    mod_idx: self.mod_idx,
                },
                Vec::new(),
                Vec::new(),
            );
        }
    }

    fn expr_is_borrowed(&self, e: &'a ast::Expr) -> bool {
        match &e.kind {
            ast::ExprKind::Borrow { .. } => true,
            ast::ExprKind::Name(n) => self.borrowed_vars.contains(n.as_str()),
            ast::ExprKind::Group(x) | ast::ExprKind::Ascribed { value: x, .. } => {
                self.expr_is_borrowed(x)
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => false,
        }
    }

    fn resolve_closure_nodes(&self, e: &'a ast::Expr) -> Vec<usize> {
        let key = e as *const ast::Expr as usize;
        if let Some(cached) = self.expr_closures.get(&key) {
            return cached.clone();
        }
        match &e.kind {
            ast::ExprKind::Closure { .. } => self
                .reg
                .closure_expr_to_node
                .get(&key)
                .copied()
                .into_iter()
                .collect(),
            ast::ExprKind::Name(n) => self
                .var_closures
                .get(n.as_str())
                .cloned()
                .unwrap_or_default(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::NumericCast { expr: x, .. }
            | ast::ExprKind::Ascribed { value: x, .. } => self.resolve_closure_nodes(x),
            ast::ExprKind::If {
                then_body,
                else_body,
                ..
            } => {
                let mut out = then_body
                    .tail
                    .as_deref()
                    .map(|t| self.resolve_closure_nodes(t))
                    .unwrap_or_default();
                if let Some(eb) = else_body {
                    Self::merge_closures(&mut out, self.resolve_closure_nodes(eb));
                }
                out
            }
            ast::ExprKind::Coalesce {
                expr: then_value,
                else_expr: else_value,
            } => {
                let mut out = self.resolve_closure_nodes(then_value);
                Self::merge_closures(&mut out, self.resolve_closure_nodes(else_value));
                out
            }
            ast::ExprKind::Match { arms, .. } => {
                let mut out = Vec::new();
                for arm in arms {
                    Self::merge_closures(&mut out, self.resolve_closure_nodes(&arm.body));
                }
                out
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => Vec::new(),
        }
    }

    fn collect_arg_meta_exprs(&self, arguments: &[&'a ast::Expr], arg_offset: usize) -> ArgMeta {
        let mut forwarded = Vec::new();
        let mut closures = Vec::new();
        for (i, a) in arguments.iter().enumerate() {
            for owner_param in self.base_param_indices(a) {
                forwarded.push((i + arg_offset, owner_param));
            }
            for cl in self.resolve_closure_nodes(a) {
                closures.push((i + arg_offset, cl));
            }
        }
        ArgMeta {
            forwarded,
            closures,
        }
    }

    fn walk_call_invocation(&mut self, callee: &'a ast::Expr, arg_exprs: &[&'a ast::Expr]) {
        // Walk arguments first so inline closure literals are registered before
        // `collect_arg_meta_exprs` resolves their node IDs.
        for a in arg_exprs {
            self.walk_expr(a);
        }
        let mut unwrapped = callee;
        while let ast::ExprKind::TypeApply { callee: inner, .. } | ast::ExprKind::Group(inner) =
            &unwrapped.kind
        {
            unwrapped = inner.as_ref();
        }
        if self.expr_dyn_shape(unwrapped) == DynCallableShape::Direct {
            self.info.direct_suspend = true;
        }
        if let ast::ExprKind::Name(n) = &unwrapped.kind {
            let mut handled_local = false;
            if let Some(owner_params) = self.param_indices.get(n.as_str()).cloned() {
                for owner_param in owner_params {
                    self.info.direct_invoked_params.push(owner_param);
                }
                handled_local = true;
            }
            if let Some(cls) = self.var_closures.get(n.as_str()).cloned() {
                let meta = self.collect_arg_meta_exprs(arg_exprs, 0);
                for cl_id in cls {
                    self.push_call(
                        AstCallTarget::DirectNode(cl_id),
                        meta.forwarded.clone(),
                        meta.closures.clone(),
                    );
                }
                handled_local = true;
            }
            if !handled_local
                && !self.var_types.contains_key(n.as_str())
                && !self.var_dyn_shapes.contains_key(n.as_str())
            {
                if is_direct_suspend_intrinsic(n.as_str())
                    && !self.index.defined_free_fns[self.mod_idx].contains(n.as_str())
                {
                    self.info.direct_suspend = true;
                } else {
                    let meta = self.collect_arg_meta_exprs(arg_exprs, 0);
                    self.push_call(
                        AstCallTarget::Free {
                            mod_idx: self.mod_idx,
                            name: n.as_str(),
                        },
                        meta.forwarded,
                        meta.closures,
                    );
                }
            }
        } else if let ast::ExprKind::Member {
            object,
            member: ast::MemberName::Name(m),
        } = &unwrapped.kind
        {
            self.walk_expr(object);
            if matches!(m.as_str(), "push" | "try_push" | "insert" | "set")
                && arg_exprs
                    .iter()
                    .any(|a| self.expr_dyn_shape(a) != DynCallableShape::None)
            {
                let mut base = object.as_ref();
                while let ast::ExprKind::Borrow { expr: inner, .. }
                | ast::ExprKind::Deref { expr: inner }
                | ast::ExprKind::NumericCast { expr: inner, .. }
                | ast::ExprKind::Group(inner) = &base.kind
                {
                    base = inner.as_ref();
                }
                if let ast::ExprKind::Name(n) = &base.kind {
                    self.join_dyn_shape(n.as_str(), DynCallableShape::Container);
                    if let Some(decls) = self.block_decls.last()
                        && !decls.contains(n.as_str())
                        && let Some(assigns) = self.pending_outer_assigns.last_mut()
                    {
                        assigns.push((
                            n.as_str(),
                            Vec::new(),
                            Vec::new(),
                            DynCallableShape::Container,
                        ));
                    }
                }
            }
            self.record_member_call(object, m.as_str(), arg_exprs);
        } else {
            self.walk_expr(callee);
            if self.expr_dyn_shape(unwrapped) == DynCallableShape::Direct {
                self.info.direct_suspend = true;
            }
            for owner_param in self.base_param_indices(unwrapped) {
                self.info.direct_invoked_params.push(owner_param);
            }
            let cls = self.resolve_closure_nodes(unwrapped);
            if !cls.is_empty() {
                let meta = self.collect_arg_meta_exprs(arg_exprs, 0);
                for cl_id in cls {
                    self.push_call(
                        AstCallTarget::DirectNode(cl_id),
                        meta.forwarded.clone(),
                        meta.closures.clone(),
                    );
                }
            }
        }
    }

    fn walk_block(&mut self, b: &'a ast::Block) {
        self.walk_scoped(|this| {
            for s in &b.statements {
                this.walk_stmt(s);
            }
            if let Some(tail) = &b.tail {
                this.walk_expr(tail);
            }
        });
    }

    fn walk_cond(&mut self, c: &'a ast::Condition) {
        match c {
            ast::Condition::Expression(e) => self.walk_expr(e),
            ast::Condition::Let { value, .. } => self.walk_expr(value),
        }
    }

    fn walk_stmt(&mut self, s: &'a ast::Stmt) {
        match &s.kind {
            ast::StmtKind::Binding {
                pattern, ty, value, ..
            } => {
                self.walk_expr(value);
                let dyn_shape = ty
                    .as_ref()
                    .map(ty_dyn_callable_shape)
                    .unwrap_or(DynCallableShape::None)
                    .join(self.expr_dyn_shape(value));
                let owner_params = self.base_param_indices(value);
                let cls = self.resolve_closure_nodes(value);
                if let ast::PatternKind::Name(n) = &pattern.kind {
                    let orig = ty
                        .as_ref()
                        .and_then(|tref| {
                            self.index.resolve_type_ref(self.mod_idx, tref, self.owner)
                        })
                        .or_else(|| self.expr_origin(value));
                    let is_ref = ty.as_ref().is_some_and(ty_is_ref) || self.expr_is_borrowed(value);
                    self.bind_local_name(n.as_str(), orig, is_ref, owner_params, cls, dyn_shape);
                } else {
                    self.bind_pattern(pattern, &owner_params, &cls, dyn_shape);
                }
            }
            ast::StmtKind::Discard(v) | ast::StmtKind::Expression { expr: v, .. } => {
                self.walk_expr(v);
            }
            ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
            ast::StmtKind::Defer(b) => self.walk_block(b),
            ast::StmtKind::Assign { target, value, .. } => {
                self.walk_expr(target);
                self.walk_expr(value);
                if let ast::ExprKind::Name(n) = &target.kind {
                    let owners = self.base_param_indices(value);
                    let cls = self.resolve_closure_nodes(value);
                    let dyn_shape = self.expr_dyn_shape(value);
                    self.push_param_indices(n.as_str(), owners.clone());
                    self.push_var_closures(n.as_str(), cls.clone());
                    self.join_dyn_shape(n.as_str(), dyn_shape);
                    if let Some(decls) = self.block_decls.last()
                        && !decls.contains(n.as_str())
                        && let Some(assigns) = self.pending_outer_assigns.last_mut()
                    {
                        assigns.push((n.as_str(), owners, cls, dyn_shape));
                    }
                } else if let ast::ExprKind::Index { object, .. } = &target.kind
                    && self.expr_dyn_shape(value) != DynCallableShape::None
                {
                    let mut base = object.as_ref();
                    while let ast::ExprKind::Borrow { expr: inner, .. }
                    | ast::ExprKind::Deref { expr: inner }
                    | ast::ExprKind::NumericCast { expr: inner, .. }
                    | ast::ExprKind::Group(inner) = &base.kind
                    {
                        base = inner.as_ref();
                    }
                    if let ast::ExprKind::Name(n) = &base.kind {
                        self.join_dyn_shape(n.as_str(), DynCallableShape::Container);
                        if let Some(decls) = self.block_decls.last()
                            && !decls.contains(n.as_str())
                            && let Some(assigns) = self.pending_outer_assigns.last_mut()
                        {
                            assigns.push((
                                n.as_str(),
                                Vec::new(),
                                Vec::new(),
                                DynCallableShape::Container,
                            ));
                        }
                    }
                }
            }
            ast::StmtKind::CoalesceAssign { target, value }
            | ast::StmtKind::XorAssign { target, value } => {
                self.walk_expr(target);
                self.walk_expr(value);
            }
        }
    }

    fn walk_expr(&mut self, e: &'a ast::Expr) {
        match &e.kind {
            // Register each closure literal ONCE as a first-class graph node capturing
            // the current lexical environment without marking the enclosing node suspending.
            ast::ExprKind::Closure { .. } => {
                let _ = self.register_closure(e);
            }
            // `go` introduces an implicit task-scope wait at scope exit, which suspends.
            ast::ExprKind::Go { .. } => {
                self.info.direct_suspend = true;
            }
            ast::ExprKind::Match { value, arms } => {
                self.walk_expr(value);
                let scrut_params = self.base_param_indices(value);
                let scrut_cls = self.resolve_closure_nodes(value);
                let scrut_dyn = self.expr_dyn_shape(value);
                let mut merged_params = Vec::new();
                let mut merged_cls = Vec::new();
                let mut merged_dyn = DynCallableShape::None;
                for a in arms {
                    let (arm_params, arm_cls, arm_dyn) = self.walk_scoped(|this| {
                        this.bind_pattern(&a.pattern, &scrut_params, &scrut_cls, scrut_dyn);
                        if let Some(g) = &a.guard {
                            this.walk_expr(g);
                        }
                        this.walk_expr(&a.body);
                        (
                            this.base_param_indices(&a.body),
                            this.resolve_closure_nodes(&a.body),
                            this.expr_dyn_shape(&a.body),
                        )
                    });
                    Self::merge_params(&mut merged_params, arm_params);
                    Self::merge_closures(&mut merged_cls, arm_cls);
                    merged_dyn = merged_dyn.join(arm_dyn);
                }
                self.record_expr_sources(e, merged_params, merged_cls, merged_dyn);
            }
            ast::ExprKind::Select { arms } => {
                self.info.direct_suspend = true;
                for a in arms {
                    self.walk_expr(&a.candidate);
                    self.walk_scoped(|this| {
                        this.bind_pattern(&a.pattern, &[], &[], DynCallableShape::None);
                        this.walk_expr(&a.handler);
                    });
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                let arg_exprs: Vec<&'a ast::Expr> = arguments.iter().map(|a| &a.value).collect();
                self.walk_call_invocation(callee, &arg_exprs);
            }
            ast::ExprKind::Pipeline { input, target } => {
                self.walk_call_invocation(target, &[input.as_ref()]);
            }
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Not { expr: x }
            | ast::ExprKind::Neg { expr: x }
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::NumericCast { expr: x, .. }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::AddrOf { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::TypeApply { callee: x, .. }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::MetaEval(x)
            | ast::ExprKind::MetaSplice(x) => self.walk_expr(x),
            ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            } => {
                self.walk_expr(left);
                let mut merged_params = self.base_param_indices(left);
                let mut merged_cls = self.resolve_closure_nodes(left);
                let mut merged_dyn = self.expr_dyn_shape(left).unwrap_container();
                let (rp, rc, rd) = self.walk_scoped(|this| {
                    this.walk_expr(right);
                    (
                        this.base_param_indices(right),
                        this.resolve_closure_nodes(right),
                        this.expr_dyn_shape(right),
                    )
                });
                Self::merge_params(&mut merged_params, rp);
                Self::merge_closures(&mut merged_cls, rc);
                merged_dyn = merged_dyn.join(rd);
                self.record_expr_sources(e, merged_params, merged_cls, merged_dyn);
            }
            ast::ExprKind::Binary { left, right, .. }
            | ast::ExprKind::Xor { left, right }
            | ast::ExprKind::Index {
                object: left,
                index: right,
            } => {
                self.walk_expr(left);
                self.walk_expr(right);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                self.walk_expr(object);
                if let Some(s) = start {
                    self.walk_expr(s);
                }
                if let Some(en) = end {
                    self.walk_expr(en);
                }
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                self.walk_expr(expr);
                let mut pending_member: Option<&'a str> = None;
                for (si, st) in postfix.iter().enumerate() {
                    match st {
                        ast::ChainStep::Member {
                            member: ast::MemberName::Name(m),
                            ..
                        } => {
                            pending_member = Some(m.as_str());
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.walk_expr(&a.value);
                            }
                            if let Some(m) = pending_member.take() {
                                let arg_exprs: Vec<&'a ast::Expr> =
                                    arguments.iter().map(|a| &a.value).collect();
                                if si == 1 {
                                    self.record_member_call(expr, m, &arg_exprs);
                                } else {
                                    let meta = self.collect_arg_meta_exprs(&arg_exprs, 1);
                                    self.push_call(
                                        AstCallTarget::UnresolvedMethod {
                                            mod_idx: self.mod_idx,
                                            method: m,
                                        },
                                        meta.forwarded,
                                        meta.closures,
                                    );
                                }
                            } else if self.expr_dyn_shape(expr).unwrap_container()
                                == DynCallableShape::Direct
                            {
                                self.info.direct_suspend = true;
                            }
                        }
                        ast::ChainStep::Index { index, .. } => {
                            pending_member = None;
                            self.walk_expr(index);
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            pending_member = None;
                            if let Some(s) = start {
                                self.walk_expr(s);
                            }
                            if let Some(en) = end {
                                self.walk_expr(en);
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::NumericCast { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {
                            if !matches!(st, ast::ChainStep::TypeApply { .. }) {
                                pending_member = None;
                            }
                        }
                    }
                }
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.walk_cond(condition);
                let (mut merged_params, mut merged_cls, mut merged_dyn) =
                    self.walk_scoped(|this| {
                        if let ast::Condition::Let { pattern, value } = condition.as_ref() {
                            let vp = this.base_param_indices(value);
                            let vc = this.resolve_closure_nodes(value);
                            let vd = this.expr_dyn_shape(value);
                            this.bind_pattern(pattern, &vp, &vc, vd);
                        }
                        for st in &then_body.statements {
                            this.walk_stmt(st);
                        }
                        if let Some(tail) = &then_body.tail {
                            this.walk_expr(tail);
                            (
                                this.base_param_indices(tail),
                                this.resolve_closure_nodes(tail),
                                this.expr_dyn_shape(tail),
                            )
                        } else {
                            (Vec::new(), Vec::new(), DynCallableShape::None)
                        }
                    });
                if let Some(eb) = else_body {
                    let (ep, ec, ed) = self.walk_scoped(|this| {
                        this.walk_expr(eb);
                        (
                            this.base_param_indices(eb),
                            this.resolve_closure_nodes(eb),
                            this.expr_dyn_shape(eb),
                        )
                    });
                    Self::merge_params(&mut merged_params, ep);
                    Self::merge_closures(&mut merged_cls, ec);
                    merged_dyn = merged_dyn.join(ed);
                }
                self.record_expr_sources(e, merged_params, merged_cls, merged_dyn);
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                self.walk_cond(condition);
                self.walk_scoped(|this| {
                    if let ast::Condition::Let { pattern, value } = condition.as_ref() {
                        let vp = this.base_param_indices(value);
                        let vc = this.resolve_closure_nodes(value);
                        let vd = this.expr_dyn_shape(value);
                        this.bind_pattern(pattern, &vp, &vc, vd);
                    }
                    for st in &body.statements {
                        this.walk_stmt(st);
                    }
                    if let Some(tail) = &body.tail {
                        this.walk_expr(tail);
                    }
                });
            }
            ast::ExprKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                self.walk_expr(iterable);
                self.record_for_method_call(iterable, "next");
                // Borrowed iteration (`for x in it~` or `for x in cursor` where `cursor: I~`)
                // never auto-invokes `close(self)` (`spec/async.md §8`).
                if !self.expr_is_borrowed(iterable) {
                    self.record_for_close_call(iterable);
                }
                let elem_dyn = self.expr_dyn_shape(iterable).unwrap_container();
                self.walk_scoped(|this| {
                    this.bind_pattern(pattern, &[], &[], elem_dyn);
                    for st in &body.statements {
                        this.walk_stmt(st);
                    }
                    if let Some(tail) = &body.tail {
                        this.walk_expr(tail);
                    }
                });
            }
            ast::ExprKind::Loop { body, .. } => {
                self.walk_block(body);
            }
            ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
                for x in xs {
                    self.walk_expr(x);
                }
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                self.walk_expr(value);
                self.walk_expr(length);
            }
            ast::ExprKind::Record {
                ty, base, fields, ..
            } => {
                if let Some(t) = ty {
                    self.walk_expr(t);
                }
                if let Some(b) = base {
                    self.walk_expr(b);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.walk_expr(v);
                    }
                }
            }
            ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::Block { block, .. }
            | ast::ExprKind::Unsafe(block)
            | ast::ExprKind::Merge { body: block, .. } => {
                let (params, cls, dyn_shape) = self.walk_scoped(|this| {
                    for s in &block.statements {
                        this.walk_stmt(s);
                    }
                    if let Some(tail) = &block.tail {
                        this.walk_expr(tail);
                        (
                            this.base_param_indices(tail),
                            this.resolve_closure_nodes(tail),
                            this.expr_dyn_shape(tail),
                        )
                    } else {
                        (Vec::new(), Vec::new(), DynCallableShape::None)
                    }
                });
                self.record_expr_sources(e, params, cls, dyn_shape);
            }
            ast::ExprKind::MetaBlock { block, .. } => {
                self.walk_block(block);
            }
            ast::ExprKind::SerialBlock { body: block, .. } => {
                self.info.direct_suspend = true;
                self.info.direct_serial = true;
                let (params, cls, dyn_shape) = self.walk_scoped(|this| {
                    for s in &block.statements {
                        this.walk_stmt(s);
                    }
                    if let Some(tail) = &block.tail {
                        this.walk_expr(tail);
                        (
                            this.base_param_indices(tail),
                            this.resolve_closure_nodes(tail),
                            this.expr_dyn_shape(tail),
                        )
                    } else {
                        (Vec::new(), Vec::new(), DynCallableShape::None)
                    }
                });
                self.record_expr_sources(e, params, cls, dyn_shape);
            }
            ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
                if let Some(x) = opt {
                    self.walk_expr(x);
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
}

fn fn_has_with_sync(f: &ast::Function) -> bool {
    f.with_contract.as_ref().is_some_and(|c| {
        c.items
            .iter()
            .any(|it| matches!(it, ast::ContractItem::Sync(_)))
    })
}

/// Computes transitive suspend summaries across all loaded modules in `modules`
/// in strict `O(AST + V + E)` time using first-class closure nodes and
/// `impl std.iter.Close`-only implicit `for`-loop close edges.
pub(crate) fn compute_program_suspend_summaries(
    modules: &[ModuleInput<'_>],
) -> Vec<ModuleSuspendSummary> {
    let mod_count = modules.len();
    let index = ProgramIndex::build(modules);

    // `(mod_idx, owner_origin_opt, impl_target_opt, is_std_iter_close_impl, fn_ast)`
    type FnWorkItem<'a> = (
        usize,
        Option<TypeOrigin<'a>>,
        Option<&'a ast::TypeRef>,
        bool,
        &'a ast::Function,
    );
    let mut fns: Vec<FnWorkItem<'_>> = Vec::new();
    for (mi, m) in modules.iter().enumerate() {
        for item in &m.ast.items {
            match &item.kind {
                ast::ItemKind::Function(f) => fns.push((mi, None, None, false, f)),
                ast::ItemKind::Aggregate(agg) => {
                    let o = Some(TypeOrigin::Local {
                        mod_idx: mi,
                        name: agg.name.as_str(),
                    });
                    for mem in &agg.methods {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push((mi, o, None, false, f));
                        }
                    }
                }
                ast::ItemKind::Impl(imp) => {
                    let o = index.resolve_type_ref(mi, &imp.target, None);
                    let is_std_iter_close = !imp.negative
                        && imp
                            .trait_type
                            .as_ref()
                            .is_some_and(|tt| index.is_std_iter_close_trait(mi, tt));
                    for mem in &imp.members {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push((mi, o, Some(&imp.target), is_std_iter_close, f));
                        }
                    }
                }
                ast::ItemKind::Trait(tr) => {
                    let o = Some(TypeOrigin::Local {
                        mod_idx: mi,
                        name: tr.name.as_str(),
                    });
                    for mem in &tr.members {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push((mi, o, None, false, f));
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

    let fn_count = fns.len();
    let mut top_by_mod_name: HashMap<(usize, &str), Vec<usize>> = HashMap::with_capacity(fn_count);
    let mut method_by_mod_owner: HashMap<(usize, &str, &str), Vec<usize>> =
        HashMap::with_capacity(fn_count);
    let mut method_by_mod_name: HashMap<(usize, &str), Vec<usize>> =
        HashMap::with_capacity(fn_count);
    let mut close_impl_by_mod_owner: HashMap<(usize, &str), Vec<usize>> = HashMap::new();
    let mut close_impl_by_mod: HashMap<usize, Vec<usize>> = HashMap::new();

    for (idx, &(mi, owner, _, is_std_iter_close, f)) in fns.iter().enumerate() {
        if let Some(TypeOrigin::Local {
            mod_idx: om,
            name: oname,
        }) = owner
        {
            method_by_mod_owner
                .entry((om, oname, f.name.as_str()))
                .or_default()
                .push(idx);
            method_by_mod_name
                .entry((mi, f.name.as_str()))
                .or_default()
                .push(idx);
            if is_std_iter_close && f.name == "close" {
                close_impl_by_mod_owner
                    .entry((om, oname))
                    .or_default()
                    .push(idx);
                close_impl_by_mod.entry(mi).or_default().push(idx);
            }
        } else {
            top_by_mod_name
                .entry((mi, f.name.as_str()))
                .or_default()
                .push(idx);
        }
    }

    // Single O(AST) pass over all functions and nested closures: each function gets
    // node `0..fn_count` and each closure literal gets a unique node `>= fn_count`.
    let mut reg = ClosureRegistry {
        closure_expr_to_node: HashMap::new(),
        nodes: (0..fn_count)
            .map(|_| NodeCallInfo {
                enclosing_fn_with_sync: false,
                direct_suspend: false,
                direct_serial: false,
                calls: Vec::new(),
                direct_invoked_params: Vec::new(),
                direct_param_methods: Vec::new(),
            })
            .collect(),
    };

    for (fn_idx, &(mi, owner, impl_target, _, f)) in fns.iter().enumerate() {
        if matches!(f.body, ast::FunctionBody::Declaration) {
            let with_sync = fn_has_with_sync(f);
            reg.nodes[fn_idx] = NodeCallInfo {
                enclosing_fn_with_sync: with_sync,
                direct_suspend: !with_sync,
                direct_serial: false,
                calls: Vec::new(),
                direct_invoked_params: Vec::new(),
                direct_param_methods: Vec::new(),
            };
            continue;
        }
        collect_ast_fn_calls(fn_idx, mi, f, owner, impl_target, &index, &mut reg);
    }

    let nodes = reg.nodes;
    let total_nodes = nodes.len();

    enum ResolvedCallees<'m> {
        Single(usize),
        Slice(&'m [usize]),
        None,
    }

    fn resolve_callees<'m, 's>(
        target: &AstCallTarget<'s>,
        top_by_mod_name: &'m HashMap<(usize, &'s str), Vec<usize>>,
        method_by_mod_owner: &'m HashMap<(usize, &'s str, &'s str), Vec<usize>>,
        method_by_mod_name: &'m HashMap<(usize, &'s str), Vec<usize>>,
        close_impl_by_mod_owner: &'m HashMap<(usize, &'s str), Vec<usize>>,
        close_impl_by_mod: &'m HashMap<usize, Vec<usize>>,
    ) -> ResolvedCallees<'m> {
        match *target {
            AstCallTarget::DirectNode(id) => ResolvedCallees::Single(id),
            AstCallTarget::Free { mod_idx, name } => top_by_mod_name
                .get(&(mod_idx, name))
                .map_or(ResolvedCallees::None, |v| ResolvedCallees::Slice(v)),
            AstCallTarget::Qualified {
                mod_idx,
                owner,
                method,
            } => method_by_mod_owner
                .get(&(mod_idx, owner, method))
                .map_or(ResolvedCallees::None, |v| ResolvedCallees::Slice(v)),
            AstCallTarget::UnresolvedMethod { mod_idx, method } => method_by_mod_name
                .get(&(mod_idx, method))
                .map_or(ResolvedCallees::None, |v| ResolvedCallees::Slice(v)),
            AstCallTarget::StdIterClose { mod_idx, owner } => close_impl_by_mod_owner
                .get(&(mod_idx, owner))
                .map_or(ResolvedCallees::None, |v| ResolvedCallees::Slice(v)),
            AstCallTarget::UnresolvedStdIterClose { mod_idx } => close_impl_by_mod
                .get(&mod_idx)
                .map_or(ResolvedCallees::None, |v| ResolvedCallees::Slice(v)),
            AstCallTarget::ExternalUnloaded => ResolvedCallees::None,
        }
    }

    // Phase 1: Unified worklist activating reachable closure nodes and propagating both
    // callable parameter invocations (`invokes_param`) and parameter method calls
    // (`invokes_param_method`) across functions, nested closures, and forwarding chains.
    // Every node activates at most once; every `(node, param_idx)` and
    // `(node, param_idx, method)` enters its worklist at most once.
    let mut activated = vec![false; total_nodes];
    let mut may_suspend = vec![false; total_nodes];
    let mut enters_serial = vec![false; total_nodes];
    let mut callers_of: Vec<Vec<usize>> = vec![Vec::new(); total_nodes];
    let mut invokes_param: Vec<HashSet<usize>> = vec![HashSet::new(); total_nodes];
    let mut invokes_param_method: Vec<HashSet<(usize, &str)>> = vec![HashSet::new(); total_nodes];
    let mut activate_queue: Vec<usize> = (0..fn_count).collect();
    let mut param_worklist: Vec<(usize, usize)> = Vec::new();
    let mut method_worklist: Vec<(usize, usize, &str)> = Vec::new();
    let mut forward_param_edges: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();
    let mut closure_watchers: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();

    while !activate_queue.is_empty() || !param_worklist.is_empty() || !method_worklist.is_empty() {
        while let Some(node_idx) = activate_queue.pop() {
            if activated[node_idx] {
                continue;
            }
            activated[node_idx] = true;
            let info = &nodes[node_idx];
            if info.direct_suspend {
                may_suspend[node_idx] = true;
            }
            if info.direct_serial {
                enters_serial[node_idx] = true;
            }
            for &(owner_node, pidx) in &info.direct_invoked_params {
                if invokes_param[owner_node].insert(pidx) {
                    param_worklist.push((owner_node, pidx));
                }
            }
            for &((owner_node, pidx), method) in &info.direct_param_methods {
                if invokes_param_method[owner_node].insert((pidx, method)) {
                    method_worklist.push((owner_node, pidx, method));
                }
            }
            for call in &info.calls {
                if matches!(call.target, AstCallTarget::ExternalUnloaded) {
                    if !info.enclosing_fn_with_sync {
                        may_suspend[node_idx] = true;
                    }
                    continue;
                }
                let resolved = resolve_callees(
                    &call.target,
                    &top_by_mod_name,
                    &method_by_mod_owner,
                    &method_by_mod_name,
                    &close_impl_by_mod_owner,
                    &close_impl_by_mod,
                );
                let single_buf;
                let callees: &[usize] = match resolved {
                    ResolvedCallees::Single(id) => {
                        single_buf = [id];
                        &single_buf
                    }
                    ResolvedCallees::Slice(s) => s,
                    ResolvedCallees::None => &[],
                };
                for &callee_idx in callees {
                    if callee_idx != node_idx {
                        callers_of[callee_idx].push(node_idx);
                    }
                    if callee_idx >= fn_count && !activated[callee_idx] {
                        activate_queue.push(callee_idx);
                    }
                    for &(arg_pos, (owner_node, owner_pidx)) in &call.forwarded_params {
                        forward_param_edges
                            .entry((callee_idx, arg_pos))
                            .or_default()
                            .push((owner_node, owner_pidx));
                        if invokes_param[callee_idx].contains(&arg_pos)
                            && invokes_param[owner_node].insert(owner_pidx)
                        {
                            param_worklist.push((owner_node, owner_pidx));
                        }
                        let existing_methods: Vec<&str> = invokes_param_method[callee_idx]
                            .iter()
                            .filter_map(|&(cp, m)| (cp == arg_pos).then_some(m))
                            .collect();
                        for m in existing_methods {
                            if invokes_param_method[owner_node].insert((owner_pidx, m)) {
                                method_worklist.push((owner_node, owner_pidx, m));
                            }
                        }
                    }
                    for &(arg_pos, cl_node_id) in &call.closure_args {
                        if invokes_param[callee_idx].contains(&arg_pos) {
                            if cl_node_id != node_idx {
                                callers_of[cl_node_id].push(node_idx);
                            }
                            if !activated[cl_node_id] {
                                activate_queue.push(cl_node_id);
                            }
                        } else {
                            closure_watchers
                                .entry((callee_idx, arg_pos))
                                .or_default()
                                .push((node_idx, cl_node_id));
                        }
                    }
                }
            }
        }

        while let Some((callee_idx, arg_pos)) = param_worklist.pop() {
            if let Some(waiters) = forward_param_edges.get(&(callee_idx, arg_pos)) {
                for &(owner_node, owner_pidx) in waiters {
                    if invokes_param[owner_node].insert(owner_pidx) {
                        param_worklist.push((owner_node, owner_pidx));
                    }
                }
            }
            if let Some(watchers) = closure_watchers.remove(&(callee_idx, arg_pos)) {
                for (caller_idx, cl_node_id) in watchers {
                    if cl_node_id != caller_idx {
                        callers_of[cl_node_id].push(caller_idx);
                    }
                    if !activated[cl_node_id] {
                        activate_queue.push(cl_node_id);
                    }
                }
            }
        }

        while let Some((callee_idx, arg_pos, method)) = method_worklist.pop() {
            if let Some(waiters) = forward_param_edges.get(&(callee_idx, arg_pos)) {
                for &(owner_node, owner_pidx) in waiters {
                    if invokes_param_method[owner_node].insert((owner_pidx, method)) {
                        method_worklist.push((owner_node, owner_pidx, method));
                    }
                }
            }
        }
    }

    // Phase 2: Single O(V + E) reverse-adjacency worklist propagation over the unified
    // call graph (functions + activated closure nodes).
    let mut worklist: Vec<usize> = (0..total_nodes).filter(|&i| may_suspend[i]).collect();
    while let Some(callee_idx) = worklist.pop() {
        for &caller_idx in &callers_of[callee_idx] {
            if !may_suspend[caller_idx] {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
        }
    }
    let mut serial_worklist: Vec<usize> = (0..total_nodes).filter(|&i| enters_serial[i]).collect();
    while let Some(callee_idx) = serial_worklist.pop() {
        for &caller_idx in &callers_of[callee_idx] {
            if !enters_serial[caller_idx] {
                enters_serial[caller_idx] = true;
                serial_worklist.push(caller_idx);
            }
        }
    }

    let mut summaries = (0..mod_count)
        .map(|_| ModuleSuspendSummary::default())
        .collect::<Vec<_>>();
    for (idx, &(mi, _, _, _, f)) in fns.iter().enumerate() {
        let key = (f as *const ast::Function) as usize;
        if may_suspend[idx] {
            summaries[mi].suspending_fns.insert(key);
        }
        if enters_serial[idx] {
            summaries[mi].serial_fns.insert(key);
        }
        if !invokes_param[idx].is_empty() {
            let mut params: Vec<usize> = invokes_param[idx].iter().copied().collect();
            params.sort_unstable();
            summaries[mi].invoked_params.insert(key, params);
        }
        if !invokes_param_method[idx].is_empty() {
            let mut methods: Vec<(usize, String)> = invokes_param_method[idx]
                .iter()
                .map(|&(p, m)| (p, m.to_string()))
                .collect();
            methods.sort();
            summaries[mi].invoked_param_methods.insert(key, methods);
        }
    }
    summaries
}

pub(crate) fn compute_module_suspend_summary(
    ast_mod: &ast::Module,
    _src: &str,
) -> ModuleSuspendSummary {
    let single = [ModuleInput {
        path: String::new(),
        ast: ast_mod,
        resolved_imports: None,
    }];
    compute_program_suspend_summaries(&single)
        .into_iter()
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn parse_mod(src: &str) -> ast::Module {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "test.zil", src);
        zil_syntax::parse(&unit)
            .into_result()
            .expect("parse test module")
    }

    fn fn_may_suspend(ast_mod: &ast::Module, summary: &ModuleSuspendSummary, name: &str) -> bool {
        for item in &ast_mod.items {
            if let ast::ItemKind::Function(f) = &item.kind
                && f.name == name
            {
                return summary.may_suspend(f);
            }
        }
        panic!("function `{name}` not found");
    }

    #[test]
    fn local_bound_closures_nested_closures_and_for_close_match_execution_semantics() {
        let src = r#"
import std.iter;

fn helper_cb<F: Fn() -> i64>(f: F) -> i64 {
    return f();
}

fn ignore_cb<F: Fn() -> i64>(_f: F) -> i64 {
    return 0;
}

fn wrap_nested_cb<F: Fn() -> i64>(cb: F) -> i64 {
    let g = () => {
        return cb();
    };
    return helper_cb(g);
}

pub fn inline_susp_cb() -> i64 {
    return helper_cb(() => {
        yield_now();
        return 3;
    });
}

pub fn local_bound_susp_cb() -> i64 {
    let cb = () => {
        yield_now();
        return 3;
    };
    return helper_cb(cb);
}

pub fn local_rebound_susp_cb() -> i64 {
    let cb1 = () => {
        yield_now();
        return 3;
    };
    let cb2 = cb1;
    return helper_cb(cb2);
}

pub fn local_direct_call_susp_cb() -> i64 {
    let cb = () => {
        yield_now();
        return 3;
    };
    return cb();
}

pub fn nested_closure_direct_call_susp() -> i64 {
    let inner = () => {
        yield_now();
        return 3;
    };
    let outer = () => {
        return inner();
    };
    return outer();
}

pub fn nested_closure_passed_to_helper_susp() -> i64 {
    let inner = () => {
        yield_now();
        return 3;
    };
    let outer = () => {
        return inner();
    };
    return helper_cb(outer);
}

pub fn nested_closure_uninvoked_stays_sync() -> i64 {
    let inner = () => {
        yield_now();
        return 3;
    };
    let outer = () => {
        return inner();
    };
    return ignore_cb(outer);
}

pub fn generic_param_captured_in_nested_closure_susp() -> i64 {
    return wrap_nested_cb(() => {
        yield_now();
        return 9;
    });
}

pub fn generic_param_captured_in_nested_closure_sync() -> i64 {
    return wrap_nested_cb(() => 9);
}

pub fn local_bound_sync_cb() -> i64 {
    let cb = () => 4;
    return helper_cb(cb);
}

pub fn task_captured_in_closure_susp(t: Task<i64>) -> i64 {
    let cb = () => {
        return t.wait();
    };
    return helper_cb(cb);
}

pub struct InherentOnlyCloseIter {
    cur: i64,
}

impl InherentOnlyCloseIter {
    pub fn next(self: Self~) -> Option<i64> {
        return Option.None();
    }
    pub fn close(self: Self) {
        yield_now();
    }
}

pub fn owned_for_inherent_only_close_is_not_called_and_stays_sync() -> i64 {
    let it = InherentOnlyCloseIter { cur: 0 };
    for x in it {
        return x;
    }
    return 0;
}

pub struct TraitCloseIter {
    cur: i64,
}

impl TraitCloseIter {
    pub fn next(self: Self~) -> Option<i64> {
        return Option.None();
    }
}

impl iter.Close for TraitCloseIter {
    pub fn close(self: Self) {
        yield_now();
    }
}

pub fn owned_for_trait_close_susp() -> i64 {
    let it = TraitCloseIter { cur: 0 };
    for x in it {
        return x;
    }
    return 0;
}

pub fn borrowed_for_trait_close_skips_close() -> i64 {
    var it = TraitCloseIter { cur: 0 };
    for x in it~ {
        return x;
    }
    return 0;
}

pub fn borrowed_param_for_trait_close_skips_close(it: TraitCloseIter~) -> i64 {
    for x in it {
        return x;
    }
    return 0;
}
"#;
        let m = parse_mod(src);
        let summary = compute_module_suspend_summary(&m, src);
        assert!(fn_may_suspend(&m, &summary, "inline_susp_cb"));
        assert!(
            fn_may_suspend(&m, &summary, "local_bound_susp_cb"),
            "let cb = () => {{ yield_now() }}; helper_cb(cb) must propagate suspension"
        );
        assert!(
            fn_may_suspend(&m, &summary, "local_rebound_susp_cb"),
            "rebound local closure must propagate suspension"
        );
        assert!(
            fn_may_suspend(&m, &summary, "local_direct_call_susp_cb"),
            "direct local closure call cb() must propagate suspension"
        );
        assert!(
            fn_may_suspend(&m, &summary, "nested_closure_direct_call_susp"),
            "nested closure calling outer local suspending closure directly must propagate suspension"
        );
        assert!(
            fn_may_suspend(&m, &summary, "nested_closure_passed_to_helper_susp"),
            "nested closure passed to invoking helper must propagate suspension"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "nested_closure_uninvoked_stays_sync"),
            "uninvoked nested closure must remain sync"
        );
        assert!(
            fn_may_suspend(
                &m,
                &summary,
                "generic_param_captured_in_nested_closure_susp"
            ),
            "generic callback forwarded via nested closure with suspending arg must suspend"
        );
        assert!(
            !fn_may_suspend(
                &m,
                &summary,
                "generic_param_captured_in_nested_closure_sync"
            ),
            "generic callback forwarded via nested closure with sync arg must stay sync"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "local_bound_sync_cb"),
            "pure sync local closure must remain sync"
        );
        assert!(
            fn_may_suspend(&m, &summary, "task_captured_in_closure_susp"),
            "closure capturing outer Task<i64> and calling .wait() must propagate suspension"
        );
        assert!(
            !fn_may_suspend(
                &m,
                &summary,
                "owned_for_inherent_only_close_is_not_called_and_stays_sync"
            ),
            "inherent-only close(self) without `impl std.iter.Close` is NOT auto-called by `for` and must stay sync"
        );
        assert!(
            fn_may_suspend(&m, &summary, "owned_for_trait_close_susp"),
            "owned for-loop over `impl std.iter.Close` with suspending close must propagate suspension"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "borrowed_for_trait_close_skips_close"),
            "borrowed `for x in it~` does NOT invoke close and must remain sync"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "borrowed_param_for_trait_close_skips_close"),
            "borrowed `it: TraitCloseIter~` parameter in `for x in it` does NOT invoke close"
        );
    }

    #[test]
    fn deep_forwarding_and_nested_closure_chains_propagate_linearly() {
        // 1,024-step callback forwarding chain + 256-deep nested closure chain:
        // unified O(AST + V + E) worklist finishes in milliseconds without quadratic rescans
        // or repeated closure AST re-walks.
        let n = 1024usize;
        let mut src = String::with_capacity(n * 96);
        let _ = writeln!(
            src,
            "fn leaf<F: Fn() -> i64>(f: F) -> i64 {{ return f(); }}"
        );
        for i in 0..n {
            let next = if i == 0 {
                "leaf".to_string()
            } else {
                format!("fwd_{}", i - 1)
            };
            let _ = writeln!(
                src,
                "fn fwd_{i}<F: Fn() -> i64>(f: F) -> i64 {{ return {next}(f); }}"
            );
        }
        let top = format!("fwd_{}", n - 1);
        let _ = writeln!(
            src,
            "pub fn entry_susp() -> i64 {{ let cb = () => {{ yield_now();\n return 1; }};\n return {top}(cb); }}"
        );
        let _ = writeln!(
            src,
            "pub fn entry_sync() -> i64 {{ let cb = () => 1;\n return {top}(cb); }}"
        );

        let _ = writeln!(src, "pub fn nested_chain_susp() -> i64 {{");
        let _ = writeln!(src, "    let c0 = () => {{ yield_now();\n return 1; }};");
        for i in 1..256 {
            let prev = i - 1;
            let _ = writeln!(
                src,
                "    let c{i} = () => {{ return c{prev}() + c{prev}(); }};"
            );
        }
        let _ = writeln!(src, "    return c255();");
        let _ = writeln!(src, "}}");

        let m = parse_mod(&src);
        let start = std::time::Instant::now();
        let summary = compute_module_suspend_summary(&m, &src);
        let elapsed = start.elapsed();

        assert!(
            fn_may_suspend(&m, &summary, "entry_susp"),
            "1024-deep callback forwarding chain must propagate suspension"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "entry_sync"),
            "1024-deep sync callback forwarding chain must remain sync"
        );
        assert!(
            fn_may_suspend(&m, &summary, "nested_chain_susp"),
            "256-deep DAG of nested closures calling predecessor twice must propagate in linear time"
        );
        assert!(
            elapsed.as_secs() < 5,
            "linear chains took unexpectedly long ({elapsed:?}), violating O(AST + V + E)"
        );
    }

    #[test]
    fn two_thousand_sequential_closures_and_nested_param_methods_run_linearly() {
        // 2,000 sequential closures in a single function: with undo-log environment
        // save/restore (no per-closure 4-map clones), this stays strictly linear O(AST + V + E).
        let n = 2000usize;
        let mut src = String::with_capacity(n * 48);
        let _ = writeln!(
            src,
            "fn invoke<F: Fn() -> i64>(f: F) -> i64 {{ return f(); }}"
        );
        let _ = writeln!(
            src,
            "fn ignore<F: Fn() -> i64>(_f: F) -> i64 {{ return 0; }}"
        );
        let _ = writeln!(src, "trait Src {{ fn pull(self: Self~) -> i64; }}");
        let _ = writeln!(
            src,
            "pub fn wrap_cb<F: Fn() -> i64>(cb: F) -> i64 {{ let g = () => cb();\n return invoke(g); }}"
        );
        let _ = writeln!(
            src,
            "pub fn wrap_src<S: Src>(s: S~) -> i64 {{ let g = () => s.pull();\n return invoke(g); }}"
        );
        let _ = writeln!(
            src,
            "pub fn lazy_src<S: Src>(s: S~) -> i64 {{ let g = () => s.pull();\n return ignore(g); }}"
        );
        let _ = writeln!(src, "pub fn many_seq_closures() -> i64 {{");
        let _ = writeln!(src, "    let c0 = () => {{ yield_now();\n return 1; }};");
        for i in 1..n {
            let prev = i - 1;
            let _ = writeln!(src, "    let c{i} = () => c{prev}();");
        }
        let _ = writeln!(src, "    return c{}();", n - 1);
        let _ = writeln!(src, "}}");

        let m = parse_mod(&src);
        let start = std::time::Instant::now();
        let summary = compute_module_suspend_summary(&m, &src);
        let elapsed = start.elapsed();

        assert!(
            fn_may_suspend(&m, &summary, "many_seq_closures"),
            "2000-closure chain must propagate suspension"
        );
        assert!(
            elapsed.as_secs() < 3,
            "2000 sequential closures took too long ({elapsed:?}); undo-log should be linear"
        );

        let find = |name: &str| -> &ast::Function {
            m.items
                .iter()
                .find_map(|it| {
                    if let ast::ItemKind::Function(f) = &it.kind
                        && f.name == name
                    {
                        Some(f)
                    } else {
                        None
                    }
                })
                .unwrap()
        };
        assert_eq!(summary.invoked_params(find("wrap_cb")), &[0]);
        assert!(
            summary
                .invoked_param_methods(find("wrap_src"))
                .contains(&(0, "pull".to_string())),
            "wrap_src nested closure invoking s.pull() must record (0, \"pull\")"
        );
        assert!(
            summary.invoked_param_methods(find("lazy_src")).is_empty(),
            "uninvoked nested closure in lazy_src must NOT record parameter method call"
        );
    }

    #[test]
    fn parameter_alias_reassignment_and_conditional_for_close_tracked_accurately() {
        let src = r#"
import std.iter;

pub fn pick_cb<F: Fn() -> i64>(flag: bool, a: F, b: F) -> i64 {
    var f = a;
    if flag {
        f = b;
    }
    return f();
}

pub fn branch_cb<F: Fn() -> i64>(flag: bool, a: F, b: F) -> i64 {
    let f = if flag { a } else { b };
    return f();
}

pub fn pick_iter<I: iter.Iterator>(flag: bool, a: I, b: I) -> i64 {
    var cur = a;
    if flag {
        cur = b;
    }
    var sum: i64 = 0;
    for _ in cur {
        sum += 1;
    }
    return sum;
}
"#;
        let m = parse_mod(src);
        let summary = compute_module_suspend_summary(&m, src);
        let find = |name: &str| -> &ast::Function {
            m.items
                .iter()
                .find_map(|it| {
                    if let ast::ItemKind::Function(f) = &it.kind
                        && f.name == name
                    {
                        Some(f)
                    } else {
                        None
                    }
                })
                .unwrap()
        };
        assert_eq!(
            summary.invoked_params(find("pick_cb")),
            &[1, 2],
            "reassigned alias `var f = a; f = b; f()` must record BOTH params 1 and 2"
        );
        assert_eq!(
            summary.invoked_params(find("branch_cb")),
            &[1, 2],
            "conditional alias `if flag {{ a }} else {{ b }}` must record BOTH params 1 and 2"
        );
        let iter_methods = summary.invoked_param_methods(find("pick_iter"));
        assert!(
            iter_methods.contains(&(1, "next".to_string()))
                && iter_methods.contains(&(2, "next".to_string()))
                && iter_methods.contains(&(1, "close".to_string()))
                && iter_methods.contains(&(2, "close".to_string())),
            "reassigned iterator alias must record both `next` and conditional `close` for params 1 and 2, got {iter_methods:?}"
        );
    }
}
