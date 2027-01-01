//! Source-bound independent entry qualification (`RFC v5 §三 声明来源 / 入口资格`).
//!
//! `VerifiedEntryTable` and `VerifiedWasmEntry` can only be constructed inside
//! `zil-check::fidelity` after both full fidelity checking and direct AST
//! reconciliation against `Item.public`, module path, declaration span,
//! generics, sync-ness, and exact ABI signatures.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use zil_base::{Fingerprint, NodeId, ResolvedTarget, Span, WasmAbiKind};
use zil_ir::body::{
    FnId, FnRole, FunctionOrigin, IntTy, Module, Mutability, SourceMap, TyId, TyKind,
};
use zil_syntax::ast;

use super::{FidelityError, check_fidelity_with_modules};
use crate::{VerifiedModule, VerifiedModuleSeal};

/// Independent entry resolution error (categorized as `Unsupported` or `SafeReject` by driver).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryResolveError {
    pub code: &'static str,
    pub message: String,
    pub unsupported: bool,
}

impl EntryResolveError {
    fn unsupported(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            unsupported: true,
        }
    }

    fn reject(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            unsupported: false,
        }
    }
}

/// One independently reconciled top-level function declaration bound to a verified IR `FnId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedEntryCandidate {
    pub fn_id: FnId,
    pub module_path: String,
    pub name: String,
    pub public: bool,
    pub is_root: bool,
    pub is_generic: bool,
    pub is_sync: bool,
    pub decl_span: Span,
    pub wasm_abi: Option<WasmAbiKind>,
}

/// Sealed, source-verified Wasm32 export entry bound to one exact [`VerifiedModule`] snapshot.
///
/// Only constructible via [`VerifiedEntryTable::resolve_wasm_entry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedWasmEntry {
    module_seal: VerifiedModuleSeal,
    fn_id: FnId,
    module_path: String,
    name: String,
    decl_span: Span,
    abi: WasmAbiKind,
    target: ResolvedTarget,
    declaration_identity: Fingerprint,
}

impl VerifiedWasmEntry {
    pub fn module_seal(&self) -> VerifiedModuleSeal {
        self.module_seal
    }
    pub fn belongs_to(&self, verified: &VerifiedModule) -> bool {
        self.module_seal == verified.seal()
    }
    pub fn fn_id(&self) -> FnId {
        self.fn_id
    }
    pub fn module_path(&self) -> &str {
        &self.module_path
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn decl_span(&self) -> Span {
        self.decl_span
    }
    pub fn abi(&self) -> WasmAbiKind {
        self.abi
    }
    pub fn target(&self) -> ResolvedTarget {
        self.target
    }
    pub fn declaration_identity(&self) -> Fingerprint {
        self.declaration_identity
    }
}

/// Sealed table of source-reconciled entry candidates bound to one [`VerifiedModule`] snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedEntryTable {
    module_seal: VerifiedModuleSeal,
    target: ResolvedTarget,
    fn_count: usize,
    root_module_path: String,
    candidates: Vec<VerifiedEntryCandidate>,
}

impl VerifiedEntryTable {
    pub fn module_seal(&self) -> VerifiedModuleSeal {
        self.module_seal
    }

    pub fn belongs_to(&self, verified: &VerifiedModule) -> bool {
        self.module_seal == verified.seal()
            && verified.module().functions.len() == self.fn_count
            && verified.module().target.target == self.target
    }

    pub fn target(&self) -> ResolvedTarget {
        self.target
    }

    pub fn root_module_path(&self) -> &str {
        &self.root_module_path
    }

    pub fn candidates(&self) -> &[VerifiedEntryCandidate] {
        &self.candidates
    }

    /// Resolves a verified entry function for native hosted targets (preserving
    /// existing native `main` / `--entry` rules while enforcing exact snapshot binding).
    pub fn resolve_native_entry(
        &self,
        explicit_entry: Option<&str>,
        verified: &VerifiedModule,
    ) -> Option<FnId> {
        if !self.belongs_to(verified) {
            return None;
        }
        let wanted = explicit_entry.unwrap_or("main");
        // Prefer exact root module top-level match first.
        if let Some(c) = self
            .candidates
            .iter()
            .find(|c| c.is_root && c.name == wanted && !c.is_generic)
        {
            return Some(c.fn_id);
        }
        self.candidates
            .iter()
            .find(|c| c.name == wanted && !c.is_generic)
            .map(|c| c.fn_id)
    }

    /// Resolves a Wasm32 export entry under the strict v1 contract:
    /// - Entry table MUST belong to the exact same [`VerifiedModule`] snapshot (`module_seal`);
    /// - Root module only (dependency functions never shadow or satisfy entry selection);
    /// - `pub`, non-generic, synchronous, top-level normal function;
    /// - Omitted `--entry` accepts only root `pub fn main() -> i32`;
    /// - Signature must match `scalar-v1` (`0..=4 i32 -> i32`) or `bytes-v1` (`([u8]^) -> bool`).
    pub fn resolve_wasm_entry(
        &self,
        explicit_entry: Option<&str>,
        verified: &VerifiedModule,
    ) -> Result<VerifiedWasmEntry, EntryResolveError> {
        if !self.belongs_to(verified) {
            return Err(EntryResolveError::reject(
                "E-ENTRY-MODULE-MISMATCH",
                "verified entry table does not belong to the supplied verified module",
            ));
        }

        let target_name = explicit_entry.unwrap_or("main");
        let root_matches: Vec<&VerifiedEntryCandidate> = self
            .candidates
            .iter()
            .filter(|c| c.is_root && c.name == target_name)
            .collect();

        if root_matches.is_empty() {
            let dep_exists = self
                .candidates
                .iter()
                .any(|c| !c.is_root && c.name == target_name);
            if dep_exists {
                return Err(EntryResolveError::unsupported(
                    "E-WASM32-ENTRY-NOT-IN-ROOT",
                    format!(
                        "wasm32 entry '{target_name}' must be declared in the root module (found only in a dependency module)"
                    ),
                ));
            }
            return Err(EntryResolveError::unsupported(
                "E-WASM32-ENTRY-NOT-FOUND",
                format!(
                    "wasm32 entry '{target_name}' not found as a top-level non-generic function in the root module"
                ),
            ));
        }
        if root_matches.len() > 1 {
            return Err(EntryResolveError::reject(
                "E-WASM32-ENTRY-AMBIGUOUS",
                format!("wasm32 entry '{target_name}' is ambiguous in root module"),
            ));
        }
        let cand = root_matches[0];
        if !cand.public {
            return Err(EntryResolveError::unsupported(
                "E-WASM32-ENTRY-NOT-PUBLIC",
                format!("wasm32 entry '{}' must be declared `pub`", cand.name),
            ));
        }
        if cand.is_generic {
            return Err(EntryResolveError::unsupported(
                "E-WASM32-ENTRY-GENERIC",
                format!("wasm32 entry '{}' must be non-generic", cand.name),
            ));
        }
        if !cand.is_sync {
            return Err(EntryResolveError::unsupported(
                "E-WASM32-ENTRY-ASYNC",
                format!("wasm32 entry '{}' must be synchronous", cand.name),
            ));
        }

        let Some(abi) = cand.wasm_abi else {
            return Err(EntryResolveError::unsupported(
                "E-WASM32-ENTRY-SIGNATURE",
                format!(
                    "wasm32 entry '{}' signature is unsupported (expected 0..=4 i32 -> i32 for scalar-v1 or ([u8]^) -> bool for bytes-v1)",
                    cand.name
                ),
            ));
        };

        // Omitted --entry on wasm32 only accepts zero-arg `pub fn main() -> i32`.
        if explicit_entry.is_none() && abi != (WasmAbiKind::ScalarV1 { param_count: 0 }) {
            return Err(EntryResolveError::unsupported(
                "E-WASM32-DEFAULT-MAIN-SIGNATURE",
                "wasm32 default entry without --entry requires `pub fn main() -> i32`",
            ));
        }

        let mut id_buf = Vec::with_capacity(64);
        id_buf.extend_from_slice(b"ZILWENT1\0");
        id_buf.extend_from_slice(cand.module_path.as_bytes());
        id_buf.push(0);
        id_buf.extend_from_slice(cand.name.as_bytes());
        id_buf.push(0);
        id_buf.extend_from_slice(&cand.decl_span.file.0.to_le_bytes());
        id_buf.extend_from_slice(&(cand.decl_span.start as u64).to_le_bytes());
        id_buf.extend_from_slice(&(cand.decl_span.end as u64).to_le_bytes());
        id_buf.extend_from_slice(abi.name().as_bytes());
        let declaration_identity = Fingerprint::of(&id_buf);

        Ok(VerifiedWasmEntry {
            module_seal: self.module_seal,
            fn_id: cand.fn_id,
            module_path: cand.module_path.clone(),
            name: cand.name.clone(),
            decl_span: cand.decl_span,
            abi,
            target: self.target,
            declaration_identity,
        })
    }
}

fn unwrap_group(mut ty: &ast::TypeRef) -> &ast::TypeRef {
    while let ast::TypeKind::Group(inner) = &ty.kind {
        ty = inner;
    }
    ty
}

fn ast_is_named_prim(ty: &ast::TypeRef, prim: &str) -> bool {
    matches!(
        &unwrap_group(ty).kind,
        ast::TypeKind::Named { path, args } if path.len() == 1 && path[0] == prim && args.is_empty()
    )
}

fn ast_is_readonly_u8_slice(ty: &ast::TypeRef) -> bool {
    let ast::TypeKind::Ref {
        ty: inner,
        unique: false,
        ..
    } = &unwrap_group(ty).kind
    else {
        return false;
    };
    let ast::TypeKind::Array {
        element,
        length: None,
    } = &unwrap_group(inner).kind
    else {
        return false;
    };
    ast_is_named_prim(element, "u8")
}

fn ir_is_i32(module: &Module, ty: TyId) -> bool {
    matches!(module.tys.get(ty), Some(TyKind::Int(IntTy::I32)))
}

fn ir_is_bool(module: &Module, ty: TyId) -> bool {
    matches!(module.tys.get(ty), Some(TyKind::Bool))
}

fn ir_is_readonly_u8_slice(module: &Module, ty: TyId) -> bool {
    let Some(TyKind::Ref {
        mutability: Mutability::Shared,
        pointee,
        ..
    }) = module.tys.get(ty)
    else {
        return false;
    };
    let Some(TyKind::Slice(elem)) = module.tys.get(*pointee) else {
        return false;
    };
    matches!(module.tys.get(*elem), Some(TyKind::Int(IntTy::U8)))
}

fn classify_wasm_abi(
    module: &Module,
    func: &zil_ir::body::Function,
    ast_fn: &ast::Function,
) -> Option<WasmAbiKind> {
    if func.sig.role != FnRole::Normal
        || func.sig.type_params != 0
        || func.sig.region_params != 0
        || !ast_fn.generics.is_empty()
    {
        return None;
    }
    let ret_ast = ast_fn.return_type.as_ref()?;
    let runtime_params: Vec<&ast::Param> = ast_fn.params.iter().filter(|p| !p.ghost).collect();
    let n = func.sig.params.len();
    if runtime_params.len() != n {
        return None;
    }

    // scalar-v1: 0..=4 i32 -> i32
    if n <= 4
        && func.sig.params.iter().all(|&t| ir_is_i32(module, t))
        && runtime_params
            .iter()
            .all(|p| ast_is_named_prim(&p.ty, "i32"))
        && ir_is_i32(module, func.sig.result)
        && ast_is_named_prim(ret_ast, "i32")
    {
        return Some(WasmAbiKind::ScalarV1 {
            param_count: n as u8,
        });
    }

    // bytes-v1: ([u8]^) -> bool
    if n == 1
        && ir_is_readonly_u8_slice(module, func.sig.params[0])
        && ast_is_readonly_u8_slice(&runtime_params[0].ty)
        && ir_is_bool(module, func.sig.result)
        && ast_is_named_prim(ret_ast, "bool")
    {
        return Some(WasmAbiKind::BytesV1);
    }

    None
}

struct AstTopFn<'a> {
    public: bool,
    func: &'a ast::Function,
}

/// Sealed proof token produced strictly by [`verify_fidelity_shared`] after full
/// source→IR fidelity verification (`check_fidelity_with_modules`) succeeds on
/// the exact `(Arc<Module>, Arc<SourceMap>, sources)` triple. Holding `Arc<Module>`
/// and borrowing `sources` ensures neither the IR module nor the parsed AST slice
/// can be mutated or substituted before [`verify_entries_with_fidelity`].
pub struct VerifiedFidelity<'src> {
    module: Arc<Module>,
    source_map: Arc<SourceMap>,
    sources: &'src [(&'src str, &'src ast::Module)],
}

/// Runs full source→IR fidelity verification on a shared `Arc<Module>` and
/// `Arc<SourceMap>` and returns a sealed [`VerifiedFidelity`] token that can be
/// paired with a [`VerifiedModule`] wrapping the exact same `Arc<Module>` to
/// derive [`VerifiedEntryTable`] without running fidelity verification twice.
pub fn verify_fidelity_shared<'src>(
    module: Arc<Module>,
    source_map: Arc<SourceMap>,
    sources: &'src [(&'src str, &'src ast::Module)],
) -> Result<VerifiedFidelity<'src>, FidelityError> {
    check_fidelity_with_modules(&module, &source_map, sources)?;
    Ok(VerifiedFidelity {
        module,
        source_map,
        sources,
    })
}

/// Runs full source→IR fidelity verification with validated per-module resolved
/// import edges on a shared `Arc<Module>` and `Arc<SourceMap>` and returns a
/// sealed [`VerifiedFidelity`] token.
pub fn verify_fidelity_shared_with_imports<'src>(
    module: Arc<Module>,
    source_map: Arc<SourceMap>,
    sources: &'src [(&'src str, &'src ast::Module)],
    resolved_imports: &[&[(&str, &str)]],
) -> Result<VerifiedFidelity<'src>, FidelityError> {
    super::check_fidelity_with_imports(&module, &source_map, sources, resolved_imports)?;
    Ok(VerifiedFidelity {
        module,
        source_map,
        sources,
    })
}

/// Derives a sealed [`VerifiedEntryTable`] from a [`VerifiedModule`] and an
/// already-checked [`VerifiedFidelity`] proof token, failing closed if the
/// fidelity proof was not produced for the exact same `Arc<Module>`.
pub fn verify_entries_with_fidelity<'src>(
    verified: &VerifiedModule,
    fidelity: &VerifiedFidelity<'src>,
    root_module_path: &str,
) -> Result<VerifiedEntryTable, FidelityError> {
    if !Arc::ptr_eq(&verified.shared_module(), &fidelity.module) {
        return Err(FidelityError {
            function: FnId(0),
            reason: "fidelity proof does not match verified module",
        });
    }
    derive_verified_entries(
        verified,
        &fidelity.source_map,
        fidelity.sources,
        root_module_path,
    )
}

/// Runs full source→IR fidelity verification and independently derives a sealed
/// [`VerifiedEntryTable`] directly from the parsed AST modules.
pub fn verify_fidelity_and_entries(
    verified: &VerifiedModule,
    source_map: &SourceMap,
    sources: &[(&str, &ast::Module)],
    root_module_path: &str,
) -> Result<VerifiedEntryTable, FidelityError> {
    let module = verified.module();
    check_fidelity_with_modules(module, source_map, sources)?;
    derive_verified_entries(verified, source_map, sources, root_module_path)
}

fn derive_verified_entries(
    verified: &VerifiedModule,
    source_map: &SourceMap,
    sources: &[(&str, &ast::Module)],
    root_module_path: &str,
) -> Result<VerifiedEntryTable, FidelityError> {
    let module = verified.module();

    let can_suspend = zil_semantics::compute_stackless_suspend_summary(module);

    // Index every top-level `fn` item directly from parsed ASTs by `(module_path, span)`.
    let mut ast_top_fns: HashMap<(&str, Span), AstTopFn<'_>> = HashMap::new();
    for &(mod_path, ast_mod) in sources {
        for item in &ast_mod.items {
            if let ast::ItemKind::Function(f) = &item.kind
                && ast_top_fns
                    .insert(
                        (mod_path, f.span),
                        AstTopFn {
                            public: item.public,
                            func: f,
                        },
                    )
                    .is_some()
            {
                return Err(FidelityError {
                    function: FnId(0),
                    reason: "duplicate AST top-level function declaration span",
                });
            }
        }
    }

    let mut seen_top_level: HashSet<(&str, Span)> = HashSet::new();
    let mut candidates = Vec::new();

    for fn_map in &source_map.functions {
        if fn_map.origin != FunctionOrigin::TopLevel {
            continue;
        }
        let fn_id = fn_map.function;
        let Some(ir_fn) = module.functions.get(fn_id.index()) else {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level source map references unknown function",
            });
        };
        let expected_node =
            NodeId(u32::try_from(fn_map.declaration_span.start).unwrap_or(u32::MAX));
        if fn_map.declaration != expected_node {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level source map declaration node mismatches span",
            });
        }
        let key = (fn_map.module_path.as_str(), fn_map.declaration_span);
        let Some(ast_entry) = ast_top_fns.get(&key) else {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level source map does not correspond to a parsed top-level declaration",
            });
        };
        if !seen_top_level.insert(key) {
            return Err(FidelityError {
                function: fn_id,
                reason: "duplicate top-level source map for the same declaration",
            });
        }
        let expected_ir_name = if fn_map.module_path.is_empty() {
            ast_entry.func.name.clone()
        } else {
            format!("{}.{}", fn_map.module_path, ast_entry.func.name)
        };
        if ir_fn.name != expected_ir_name {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level IR function name mismatches reconciled AST declaration",
            });
        }
        if ir_fn.sig.role != FnRole::Normal {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level source map claimed non-normal function role",
            });
        }
        let runtime_param_count = ast_entry.func.params.iter().filter(|p| !p.ghost).count();
        if ast_entry.func.generics.is_empty()
            && ir_fn.sig.region_params == 0
            && ir_fn.sig.params.len() != runtime_param_count
        {
            return Err(FidelityError {
                function: fn_id,
                reason: "top-level IR parameter count mismatches AST declaration",
            });
        }
        let is_sync = !can_suspend.get(fn_id.index()).copied().unwrap_or(false);
        let wasm_abi = classify_wasm_abi(module, ir_fn, ast_entry.func);
        candidates.push(VerifiedEntryCandidate {
            fn_id,
            module_path: fn_map.module_path.clone(),
            name: ast_entry.func.name.clone(),
            public: ast_entry.public,
            is_root: fn_map.module_path == root_module_path,
            is_generic: !ast_entry.func.generics.is_empty() || ir_fn.sig.type_params != 0,
            is_sync,
            decl_span: fn_map.declaration_span,
            wasm_abi,
        });
    }

    Ok(VerifiedEntryTable {
        module_seal: verified.seal(),
        target: module.target.target,
        fn_count: module.functions.len(),
        root_module_path: root_module_path.to_owned(),
        candidates,
    })
}
