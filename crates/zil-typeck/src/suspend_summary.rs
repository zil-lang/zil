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
    /// Call targeting an imported module not present in the loaded `modules` slice.
    ExternalUnloaded,
}

#[derive(Clone)]
struct RecordedCall<'a> {
    target: AstCallTarget<'a>,
    /// `(arg_index, param_index_of_caller)` when caller forwards a parameter.
    forwarded_params: Vec<(usize, usize)>,
    /// `(arg_index, closure_expr)` when caller passes a closure literal as arg.
    closure_args: Vec<(usize, &'a ast::Expr)>,
}

struct ArgMeta<'a> {
    forwarded: Vec<(usize, usize)>,
    closures: Vec<(usize, &'a ast::Expr)>,
}

struct FnCallInfo<'a> {
    direct_suspend: bool,
    calls: Vec<RecordedCall<'a>>,
    direct_invoked_params: Vec<usize>,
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
        | ast::TypeKind::Impl(_)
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
        | ast::TypeKind::Impl(_)
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

struct ProgramIndex<'a> {
    /// Per module: `alias -> Some(target_mod_idx)` if target is loaded, `None` if external.
    import_aliases: Vec<HashMap<&'a str, Option<usize>>>,
    /// Per module: names of types (struct/enum/trait/alias) declared in that module.
    defined_types: Vec<HashSet<&'a str>>,
    /// Per module: names of top-level functions declared in that module.
    defined_free_fns: Vec<HashSet<&'a str>>,
    /// `(mod_idx, struct_name, field_name) -> resolved field type origin`.
    field_types: HashMap<(usize, &'a str, &'a str), TypeOrigin<'a>>,
    /// `(mod_idx, owner_opt, fn_name) -> resolved return type origin`.
    fn_return_types: HashMap<(usize, Option<&'a str>, &'a str), TypeOrigin<'a>>,
}

impl<'a> ProgramIndex<'a> {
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
        for (i, m) in modules.iter().enumerate() {
            path_to_mod.insert(m.path.as_str(), i);
        }

        let mut import_aliases = vec![HashMap::new(); n];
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
                            let full = imp.path.join(".");
                            let target = path_to_mod.get(full.as_str()).copied();
                            import_aliases[i].insert(a, target);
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
            import_aliases,
            defined_types,
            defined_free_fns,
            field_types: HashMap::new(),
            fn_return_types: HashMap::new(),
        };

        for (i, m) in modules.iter().enumerate() {
            for item in &m.ast.items {
                match &item.kind {
                    ast::ItemKind::Function(f) => {
                        if let Some(rt) = &f.return_type
                            && let Some(orig) = index.resolve_type_ref(i, rt, None)
                        {
                            index
                                .fn_return_types
                                .insert((i, None, f.name.as_str()), orig);
                        }
                    }
                    ast::ItemKind::Aggregate(agg) => {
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
                        }
                        for mem in &agg.methods {
                            if let ast::ItemKind::Function(f) = &mem.kind
                                && let Some(rt) = &f.return_type
                                && let Some(orig) = index.resolve_type_ref(i, rt, Some(self_orig))
                            {
                                index
                                    .fn_return_types
                                    .insert((i, Some(agg.name.as_str()), f.name.as_str()), orig);
                            }
                        }
                    }
                    ast::ItemKind::Impl(imp) => {
                        let owner_orig = index.resolve_type_ref(i, &imp.target, None);
                        let owner_name = extract_type_tail(&imp.target);
                        if let Some(oname) = owner_name {
                            for mem in &imp.members {
                                if let ast::ItemKind::Function(f) = &mem.kind
                                    && let Some(rt) = &f.return_type
                                    && let Some(orig) = index.resolve_type_ref(i, rt, owner_orig)
                                {
                                    index
                                        .fn_return_types
                                        .insert((i, Some(oname), f.name.as_str()), orig);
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
                                && let Some(orig) = index.resolve_type_ref(i, rt, Some(self_orig))
                            {
                                index
                                    .fn_return_types
                                    .insert((i, Some(tr.name.as_str()), f.name.as_str()), orig);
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
        | ast::TypeKind::Impl(_)
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn collect_ast_fn_calls<'a>(
    mod_idx: usize,
    f: &'a ast::Function,
    owner: Option<TypeOrigin<'a>>,
    index: &ProgramIndex<'a>,
) -> FnCallInfo<'a> {
    let mut var_types: HashMap<&'a str, TypeOrigin<'a>> = HashMap::new();
    let mut borrowed_vars: HashSet<&'a str> = HashSet::new();
    let mut var_closures: HashMap<&'a str, Vec<&'a ast::Expr>> = HashMap::new();
    let mut param_indices: HashMap<&'a str, usize> = HashMap::new();
    let mut generic_trait_bounds: HashMap<&'a str, Vec<TypeOrigin<'a>>> = HashMap::new();

    for gp in &f.generics {
        if let ast::GenericParamKind::Type(bounds) = &gp.kind {
            let mut borigins = Vec::new();
            for b in bounds {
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
                if let Some(borig) = index.resolve_type_ref(mod_idx, b, owner) {
                    generic_trait_bounds.entry(tname).or_default().push(borig);
                }
            }
        }
    }
    if let Some(o) = owner {
        var_types.insert("self", o);
    }
    for (pidx, p) in f.params.iter().enumerate() {
        param_indices.insert(p.name.as_str(), pidx);
        if ty_is_ref(&p.ty) {
            borrowed_vars.insert(p.name.as_str());
        }
        if let Some(orig) = index.resolve_type_ref(mod_idx, &p.ty, owner) {
            var_types.insert(p.name.as_str(), orig);
        }
    }

    let mut info = FnCallInfo {
        direct_suspend: false,
        calls: Vec::new(),
        direct_invoked_params: Vec::new(),
    };
    let mut w = CallWalker {
        mod_idx,
        index,
        var_types,
        borrowed_vars,
        var_closures: &mut var_closures,
        param_indices,
        generic_trait_bounds: &generic_trait_bounds,
        owner,
        info: &mut info,
    };
    match &f.body {
        ast::FunctionBody::Block(b) => w.walk_block(b),
        ast::FunctionBody::Expression(e) => w.walk_expr(e),
        ast::FunctionBody::Declaration => {}
    }
    info
}

fn collect_closure_info<'a>(
    mod_idx: usize,
    closure: &'a ast::Expr,
    owner: Option<TypeOrigin<'a>>,
    generic_trait_bounds: &HashMap<&'a str, Vec<TypeOrigin<'a>>>,
    index: &ProgramIndex<'a>,
) -> FnCallInfo<'a> {
    let mut info = FnCallInfo {
        direct_suspend: false,
        calls: Vec::new(),
        direct_invoked_params: Vec::new(),
    };
    let ast::ExprKind::Closure { params, body, .. } = &closure.kind else {
        return info;
    };
    let mut var_types: HashMap<&'a str, TypeOrigin<'a>> = HashMap::new();
    let mut borrowed_vars: HashSet<&'a str> = HashSet::new();
    let mut var_closures: HashMap<&'a str, Vec<&'a ast::Expr>> = HashMap::new();
    for p in params {
        if let Some(tref) = &p.ty {
            if ty_is_ref(tref) {
                borrowed_vars.insert(p.name.as_str());
            }
            if let Some(orig) = index.resolve_type_ref(mod_idx, tref, owner) {
                var_types.insert(p.name.as_str(), orig);
            }
        }
    }
    let mut w = CallWalker {
        mod_idx,
        index,
        var_types,
        borrowed_vars,
        var_closures: &mut var_closures,
        param_indices: HashMap::new(),
        generic_trait_bounds,
        owner,
        info: &mut info,
    };
    w.walk_arrow(body);
    info
}

struct CallWalker<'a, 'b> {
    mod_idx: usize,
    index: &'b ProgramIndex<'a>,
    var_types: HashMap<&'a str, TypeOrigin<'a>>,
    borrowed_vars: HashSet<&'a str>,
    var_closures: &'b mut HashMap<&'a str, Vec<&'a ast::Expr>>,
    param_indices: HashMap<&'a str, usize>,
    generic_trait_bounds: &'b HashMap<&'a str, Vec<TypeOrigin<'a>>>,
    owner: Option<TypeOrigin<'a>>,
    info: &'b mut FnCallInfo<'a>,
}

impl<'a> CallWalker<'a, '_> {
    fn base_param_index(&self, e: &'a ast::Expr) -> Option<usize> {
        match &e.kind {
            ast::ExprKind::Name(n) => self.param_indices.get(n.as_str()).copied(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x } => self.base_param_index(x),
            ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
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
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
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
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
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
                    | ast::ExprKind::Select { .. }
                    | ast::ExprKind::Go { .. }
                    | ast::ExprKind::Closure { .. }
                    | ast::ExprKind::Tuple(_)
                    | ast::ExprKind::Array(_)
                    | ast::ExprKind::Record { .. }
                    | ast::ExprKind::Merge { .. }
                    | ast::ExprKind::SyncBlock { .. }
                    | ast::ExprKind::Block { .. }
                    | ast::ExprKind::Return(_)
                    | ast::ExprKind::Break(_)
                    | ast::ExprKind::Continue(_)
                    | ast::ExprKind::MetaEval(_)
                    | ast::ExprKind::MetaSplice(_)
                    | ast::ExprKind::MetaBlock(_)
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
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { ty: None, .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    fn push_call(
        &mut self,
        target: AstCallTarget<'a>,
        forwarded_params: Vec<(usize, usize)>,
        closure_args: Vec<(usize, &'a ast::Expr)>,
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
        forwarded_params: Vec<(usize, usize)>,
        closure_args: Vec<(usize, &'a ast::Expr)>,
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
        arguments: &'a [ast::Argument],
    ) {
        // 1. Module-qualified free function call `mod_alias.func(args...)` (arg_offset = 0).
        if let ast::ExprKind::Name(alias) = &obj.kind
            && !self.var_types.contains_key(alias.as_str())
            && let Some(&target) = self.index.import_aliases[self.mod_idx].get(alias.as_str())
        {
            let meta = self.collect_arg_meta(arguments, 0);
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
            let meta = self.collect_arg_meta(arguments, 0);
            self.record_origin_method_call(static_orig, method, meta.forwarded, meta.closures);
            return;
        }

        // 3. Instance method call `receiver.method(args...)` (arg_offset = 1 for `self`).
        let meta = self.collect_arg_meta(arguments, 1);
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
        if let Some(orig) = self.expr_origin(iterable) {
            self.record_origin_method_call(orig, method, Vec::new(), Vec::new());
        } else {
            self.push_call(
                AstCallTarget::UnresolvedMethod {
                    mod_idx: self.mod_idx,
                    method,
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
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => false,
        }
    }

    fn resolve_closure_exprs(&self, e: &'a ast::Expr) -> Vec<&'a ast::Expr> {
        match &e.kind {
            ast::ExprKind::Closure { .. } => vec![e],
            ast::ExprKind::Name(n) => self
                .var_closures
                .get(n.as_str())
                .cloned()
                .unwrap_or_default(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::Ascribed { value: x, .. } => self.resolve_closure_exprs(x),
            ast::ExprKind::If {
                then_value,
                else_value,
                ..
            } => {
                let mut out = self.resolve_closure_exprs(then_value);
                for c in self.resolve_closure_exprs(else_value) {
                    if !out.iter().any(|&p| std::ptr::eq(p, c)) {
                        out.push(c);
                    }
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
            | ast::ExprKind::Coalesce { .. }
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
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => Vec::new(),
        }
    }

    fn collect_arg_meta(&self, arguments: &'a [ast::Argument], arg_offset: usize) -> ArgMeta<'a> {
        let mut forwarded = Vec::new();
        let mut closures = Vec::new();
        for (i, a) in arguments.iter().enumerate() {
            if let Some(pidx) = self.base_param_index(&a.value) {
                forwarded.push((i + arg_offset, pidx));
            }
            for cl in self.resolve_closure_exprs(&a.value) {
                closures.push((i + arg_offset, cl));
            }
        }
        ArgMeta {
            forwarded,
            closures,
        }
    }

    fn walk_block(&mut self, b: &'a ast::Block) {
        for s in &b.statements {
            self.walk_stmt(s);
        }
    }

    fn walk_cond(&mut self, c: &'a ast::Condition) {
        match c {
            ast::Condition::Expression(e) => self.walk_expr(e),
            ast::Condition::Let { value, .. } => self.walk_expr(value),
        }
    }

    fn walk_arrow(&mut self, a: &'a ast::ArrowBody) {
        match a {
            ast::ArrowBody::Expression(e) => self.walk_expr(e),
            ast::ArrowBody::Block(b) => self.walk_block(b),
        }
    }

    fn walk_stmt(&mut self, s: &'a ast::Stmt) {
        match &s.kind {
            ast::StmtKind::Binding {
                pattern, ty, value, ..
            } => {
                self.walk_expr(value);
                if let ast::PatternKind::Name(n) = &pattern.kind {
                    if let Some(tref) = ty
                        && let Some(orig) =
                            self.index.resolve_type_ref(self.mod_idx, tref, self.owner)
                    {
                        self.var_types.insert(n.as_str(), orig);
                    } else if let Some(orig) = self.expr_origin(value) {
                        self.var_types.insert(n.as_str(), orig);
                    }
                    if ty.as_ref().is_some_and(ty_is_ref) || self.expr_is_borrowed(value) {
                        self.borrowed_vars.insert(n.as_str());
                    } else {
                        self.borrowed_vars.remove(n.as_str());
                    }
                    if let Some(pidx) = self.base_param_index(value) {
                        self.param_indices.insert(n.as_str(), pidx);
                    }
                    let cls = self.resolve_closure_exprs(value);
                    if !cls.is_empty() {
                        self.var_closures.insert(n.as_str(), cls);
                    } else {
                        self.var_closures.remove(n.as_str());
                    }
                }
            }
            ast::StmtKind::Yield(v) | ast::StmtKind::Expression(v) => self.walk_expr(v),
            ast::StmtKind::Return(opt) => {
                if let Some(v) = opt {
                    self.walk_expr(v);
                }
            }
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
            ast::StmtKind::Defer(b)
            | ast::StmtKind::Unsafe(b)
            | ast::StmtKind::Loop { body: b, .. } => self.walk_block(b),
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.walk_cond(condition);
                self.walk_block(then_body);
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => self.walk_block(b),
                        ast::ElseBranch::If(st) => self.walk_stmt(st),
                    }
                }
            }
            ast::StmtKind::While {
                condition, body, ..
            } => {
                self.walk_cond(condition);
                self.walk_block(body);
            }
            ast::StmtKind::For { iterable, body, .. } => {
                self.walk_expr(iterable);
                self.record_for_method_call(iterable, "next");
                // Borrowed iteration (`for x in it~` or `for x in cursor` where `cursor: I~`)
                // never auto-invokes `close(self)` (`spec/async.md §8`).
                if !self.expr_is_borrowed(iterable) {
                    self.record_for_method_call(iterable, "close");
                }
                self.walk_block(body);
            }
            ast::StmtKind::Match { value, arms } => {
                self.walk_expr(value);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.walk_expr(g);
                    }
                    self.walk_arrow(&a.body);
                }
            }
            ast::StmtKind::Assign { target, value, .. } => {
                self.walk_expr(target);
                self.walk_expr(value);
                if let ast::ExprKind::Name(n) = &target.kind {
                    let cls = self.resolve_closure_exprs(value);
                    if !cls.is_empty() {
                        let entry = self.var_closures.entry(n.as_str()).or_default();
                        for c in cls {
                            if !entry.iter().any(|&p| std::ptr::eq(p, c)) {
                                entry.push(c);
                            }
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
            // Closures do not suspend the enclosing function merely by being constructed.
            ast::ExprKind::Closure { .. } => {}
            // `go` introduces an implicit task-scope wait at scope exit, which suspends.
            ast::ExprKind::Go { .. } => {
                self.info.direct_suspend = true;
            }
            ast::ExprKind::Select { arms } => {
                self.info.direct_suspend = true;
                for a in arms {
                    self.walk_expr(&a.candidate);
                    self.walk_arrow(&a.handler);
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                let unwrapped = if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee.kind
                {
                    inner.as_ref()
                } else {
                    callee.as_ref()
                };
                if let ast::ExprKind::Name(n) = &unwrapped.kind {
                    if let Some(&pidx) = self.param_indices.get(n.as_str()) {
                        self.info.direct_invoked_params.push(pidx);
                    } else if let Some(cls) = self.var_closures.get(n.as_str()).cloned() {
                        // Direct invocation of a local variable bound to a closure literal (`cb()`).
                        for cl in cls {
                            let cl_info = collect_closure_info(
                                self.mod_idx,
                                cl,
                                self.owner,
                                self.generic_trait_bounds,
                                self.index,
                            );
                            if cl_info.direct_suspend {
                                self.info.direct_suspend = true;
                            }
                            self.info.calls.extend(cl_info.calls);
                        }
                    } else if !self.var_types.contains_key(n.as_str()) {
                        if is_direct_suspend_intrinsic(n.as_str())
                            && !self.index.defined_free_fns[self.mod_idx].contains(n.as_str())
                        {
                            self.info.direct_suspend = true;
                        } else {
                            let meta = self.collect_arg_meta(arguments, 0);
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
                    self.record_member_call(object, m.as_str(), arguments);
                    self.walk_expr(object);
                } else {
                    self.walk_expr(callee);
                }
                for a in arguments {
                    self.walk_expr(&a.value);
                }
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
            | ast::ExprKind::MetaSplice(x) => self.walk_expr(x),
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
                self.walk_expr(left);
                self.walk_expr(right);
            }
            ast::ExprKind::Slice { object, start, end } => {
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
                            if let Some(m) = pending_member.take() {
                                if si == 1 {
                                    self.record_member_call(expr, m, arguments);
                                } else {
                                    let meta = self.collect_arg_meta(arguments, 1);
                                    self.push_call(
                                        AstCallTarget::UnresolvedMethod {
                                            mod_idx: self.mod_idx,
                                            method: m,
                                        },
                                        meta.forwarded,
                                        meta.closures,
                                    );
                                }
                            }
                            for a in arguments {
                                self.walk_expr(&a.value);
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
                then_value,
                else_value,
            } => {
                self.walk_expr(condition);
                self.walk_expr(then_value);
                self.walk_expr(else_value);
            }
            ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
                for x in xs {
                    self.walk_expr(x);
                }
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
            ast::ExprKind::Merge { body: block, .. }
            | ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::Block { block, .. }
            | ast::ExprKind::MetaBlock(block) => self.walk_block(block),
            ast::ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.walk_expr(x);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Break(_)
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

/// Computes transitive suspend summaries across all loaded modules in `modules`.
pub(crate) fn compute_program_suspend_summaries(
    modules: &[ModuleInput<'_>],
) -> Vec<ModuleSuspendSummary> {
    let mod_count = modules.len();
    let index = ProgramIndex::build(modules);

    // `(mod_idx, owner_origin_opt, fn_ast)`
    let mut fns: Vec<(usize, Option<TypeOrigin<'_>>, &ast::Function)> = Vec::new();
    for (mi, m) in modules.iter().enumerate() {
        for item in &m.ast.items {
            match &item.kind {
                ast::ItemKind::Function(f) => fns.push((mi, None, f)),
                ast::ItemKind::Aggregate(agg) => {
                    let o = Some(TypeOrigin::Local {
                        mod_idx: mi,
                        name: agg.name.as_str(),
                    });
                    for mem in &agg.methods {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push((mi, o, f));
                        }
                    }
                }
                ast::ItemKind::Impl(imp) => {
                    let o = index.resolve_type_ref(mi, &imp.target, None);
                    for mem in &imp.members {
                        if let ast::ItemKind::Function(f) = &mem.kind {
                            fns.push((mi, o, f));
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
                            fns.push((mi, o, f));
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

    let count = fns.len();
    let mut top_by_mod_name: HashMap<(usize, &str), Vec<usize>> = HashMap::with_capacity(count);
    let mut method_by_mod_owner: HashMap<(usize, &str, &str), Vec<usize>> =
        HashMap::with_capacity(count);
    let mut method_by_mod_name: HashMap<(usize, &str), Vec<usize>> = HashMap::with_capacity(count);

    for (idx, &(mi, owner, f)) in fns.iter().enumerate() {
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
        } else {
            top_by_mod_name
                .entry((mi, f.name.as_str()))
                .or_default()
                .push(idx);
        }
    }

    fn resolve_callees<'m, 's>(
        target: &AstCallTarget<'s>,
        top_by_mod_name: &'m HashMap<(usize, &'s str), Vec<usize>>,
        method_by_mod_owner: &'m HashMap<(usize, &'s str, &'s str), Vec<usize>>,
        method_by_mod_name: &'m HashMap<(usize, &'s str), Vec<usize>>,
    ) -> Option<&'m Vec<usize>> {
        match *target {
            AstCallTarget::Free { mod_idx, name } => top_by_mod_name.get(&(mod_idx, name)),
            AstCallTarget::Qualified {
                mod_idx,
                owner,
                method,
            } => method_by_mod_owner.get(&(mod_idx, owner, method)),
            AstCallTarget::UnresolvedMethod { mod_idx, method } => {
                method_by_mod_name.get(&(mod_idx, method))
            }
            AstCallTarget::ExternalUnloaded => None,
        }
    }

    let mut may_suspend = vec![false; count];
    let mut worklist: Vec<usize> = Vec::new();
    let mut callers_of: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut fn_infos: Vec<FnCallInfo<'_>> = Vec::with_capacity(count);
    let mut invokes_param: Vec<HashSet<usize>> = vec![HashSet::new(); count];
    let mut param_worklist: Vec<(usize, usize)> = Vec::new();
    // Reverse adjacency for parameter forwarding: `(callee_idx, arg_pos) -> [(caller_idx, caller_pidx)]`.
    let mut forward_param_callers: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();

    for (caller_idx, &(mi, owner, f)) in fns.iter().enumerate() {
        if matches!(f.body, ast::FunctionBody::Declaration) {
            if !fn_has_with_sync(f) {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
            fn_infos.push(FnCallInfo {
                direct_suspend: false,
                calls: Vec::new(),
                direct_invoked_params: Vec::new(),
            });
            continue;
        }
        let info = collect_ast_fn_calls(mi, f, owner, &index);
        if info.direct_suspend {
            may_suspend[caller_idx] = true;
            worklist.push(caller_idx);
        }
        for &pidx in &info.direct_invoked_params {
            if invokes_param[caller_idx].insert(pidx) {
                param_worklist.push((caller_idx, pidx));
            }
        }
        for call in &info.calls {
            if matches!(call.target, AstCallTarget::ExternalUnloaded) {
                if !fn_has_with_sync(f) && !may_suspend[caller_idx] {
                    may_suspend[caller_idx] = true;
                    worklist.push(caller_idx);
                }
                continue;
            }
            if let Some(list) = resolve_callees(
                &call.target,
                &top_by_mod_name,
                &method_by_mod_owner,
                &method_by_mod_name,
            ) {
                for &callee_idx in list {
                    if callee_idx != caller_idx {
                        callers_of[callee_idx].push(caller_idx);
                    }
                    for &(arg_pos, caller_pidx) in &call.forwarded_params {
                        forward_param_callers
                            .entry((callee_idx, arg_pos))
                            .or_default()
                            .push((caller_idx, caller_pidx));
                    }
                }
            }
        }
        fn_infos.push(info);
    }

    // 1. Strict O(V + E) reverse-adjacency worklist propagation for callable parameter invocation.
    //    Each `(fn_idx, param_idx)` enters `param_worklist` at most once; each forwarding edge is
    //    traversed at most once.
    while let Some((callee_idx, arg_pos)) = param_worklist.pop() {
        if let Some(waiters) = forward_param_callers.get(&(callee_idx, arg_pos)) {
            for &(caller_idx, caller_pidx) in waiters {
                if invokes_param[caller_idx].insert(caller_pidx) {
                    param_worklist.push((caller_idx, caller_pidx));
                }
            }
        }
    }

    // 2. Single linear pass folding invoked closure arguments into the call graph (`callers_of`)
    //    and seeding direct-suspending closures into `worklist`.
    let empty_bounds = HashMap::new();
    for (caller_idx, info) in fn_infos.iter().enumerate() {
        let (mi, owner, f) = fns[caller_idx];
        for call in &info.calls {
            if call.closure_args.is_empty() {
                continue;
            }
            let Some(list) = resolve_callees(
                &call.target,
                &top_by_mod_name,
                &method_by_mod_owner,
                &method_by_mod_name,
            ) else {
                continue;
            };
            for &(arg_pos, cl_expr) in &call.closure_args {
                let callee_invokes = list
                    .iter()
                    .any(|&callee_idx| invokes_param[callee_idx].contains(&arg_pos));
                if !callee_invokes {
                    continue;
                }
                let cl_info = collect_closure_info(mi, cl_expr, owner, &empty_bounds, &index);
                if cl_info.direct_suspend && !may_suspend[caller_idx] {
                    may_suspend[caller_idx] = true;
                    worklist.push(caller_idx);
                }
                for c in &cl_info.calls {
                    if matches!(c.target, AstCallTarget::ExternalUnloaded) {
                        if !fn_has_with_sync(f) && !may_suspend[caller_idx] {
                            may_suspend[caller_idx] = true;
                            worklist.push(caller_idx);
                        }
                        continue;
                    }
                    if let Some(targets) = resolve_callees(
                        &c.target,
                        &top_by_mod_name,
                        &method_by_mod_owner,
                        &method_by_mod_name,
                    ) {
                        for &ti in targets {
                            if ti != caller_idx {
                                callers_of[ti].push(caller_idx);
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Single O(V + E) reverse-adjacency worklist propagation over the unified call graph
    //    (direct calls + cross-module calls + invoked closure calls).
    while let Some(callee_idx) = worklist.pop() {
        for &caller_idx in &callers_of[callee_idx] {
            if !may_suspend[caller_idx] {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
        }
    }

    let mut summaries = (0..mod_count)
        .map(|_| ModuleSuspendSummary::default())
        .collect::<Vec<_>>();
    for (idx, &(mi, _, f)) in fns.iter().enumerate() {
        if may_suspend[idx] {
            summaries[mi]
                .suspending_fns
                .insert((f as *const ast::Function) as usize);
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
    fn local_bound_closures_and_borrowed_for_loops_are_accurate() {
        let src = r#"
fn helper_cb<F: Fn() -> i64>(f: F) -> i64 {
    return f()
}

pub fn inline_susp_cb() -> i64 {
    return helper_cb(() => {
        yield_now()
        return 3
    })
}

pub fn local_bound_susp_cb() -> i64 {
    let cb = () => {
        yield_now()
        return 3
    }
    return helper_cb(cb)
}

pub fn local_rebound_susp_cb() -> i64 {
    let cb1 = () => {
        yield_now()
        return 3
    }
    let cb2 = cb1
    return helper_cb(cb2)
}

pub fn local_direct_call_susp_cb() -> i64 {
    let cb = () => {
        yield_now()
        return 3
    }
    return cb()
}

pub fn local_bound_sync_cb() -> i64 {
    let cb = () => 4
    return helper_cb(cb)
}

pub struct SuspCloseIter {
    cur: i64;
}

impl SuspCloseIter {
    pub fn next(self: Self~) -> Option<i64> {
        return Option.None()
    }
    pub fn close(self: Self) {
        yield_now()
    }
}

pub fn owned_for_susp_close() -> i64 {
    let it = SuspCloseIter { cur: 0 }
    for x in it {
        return x
    }
    return 0
}

pub fn borrowed_for_skips_close() -> i64 {
    var it = SuspCloseIter { cur: 0 }
    for x in it~ {
        return x
    }
    return 0
}

pub fn borrowed_param_for_skips_close(it: SuspCloseIter~) -> i64 {
    for x in it {
        return x
    }
    return 0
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
            !fn_may_suspend(&m, &summary, "local_bound_sync_cb"),
            "pure sync local closure must remain sync"
        );
        assert!(
            fn_may_suspend(&m, &summary, "owned_for_susp_close"),
            "owned for-loop over suspending-close iterator must propagate suspension"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "borrowed_for_skips_close"),
            "borrowed `for x in it~` does NOT invoke close and must remain sync"
        );
        assert!(
            !fn_may_suspend(&m, &summary, "borrowed_param_for_skips_close"),
            "borrowed `it: SuspCloseIter~` parameter in `for x in it` does NOT invoke close"
        );
    }

    #[test]
    fn deep_forwarding_chain_propagates_linearly() {
        // 1,024-step callback forwarding chain: O(V + E) worklist finishes in milliseconds
        // (whereas quadratic fixed-point iteration would perform >1,000,000 edge scans).
        let n = 1024usize;
        let mut src = String::with_capacity(n * 80);
        let _ = writeln!(src, "fn leaf<F: Fn() -> i64>(f: F) -> i64 {{ return f() }}");
        for i in 0..n {
            let next = if i == 0 {
                "leaf".to_string()
            } else {
                format!("fwd_{}", i - 1)
            };
            let _ = writeln!(
                src,
                "fn fwd_{i}<F: Fn() -> i64>(f: F) -> i64 {{ return {next}(f) }}"
            );
        }
        let top = format!("fwd_{}", n - 1);
        let _ = writeln!(
            src,
            "pub fn entry_susp() -> i64 {{ let cb = () => {{ yield_now()\n return 1 }}\n return {top}(cb) }}"
        );
        let _ = writeln!(
            src,
            "pub fn entry_sync() -> i64 {{ let cb = () => 1\n return {top}(cb) }}"
        );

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
            elapsed.as_secs() < 5,
            "1024-deep chain took unexpectedly long ({elapsed:?}), violating O(V + E)"
        );
    }
}
