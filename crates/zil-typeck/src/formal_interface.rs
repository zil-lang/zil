//! Formal verification interface anchors (`ZIL-0.10 §7.4`).
//!
//! Shares canonical names, types, control-flow/CFG item anchors, and source spans
//! between the compiler front-end and external proof backends (full Lean backend
//! is deferred beyond 0.10):
//! - `with` expresses permissions and effects (`sync`, `trust`, scope/field modifiable ranges).
//! - `#spec` carries formal properties (and `#spec assume` declares named external assumptions).
//! - `#proof` carries private proofs that never alter runtime ABI or public interface hashes.
//! - `trust` is NEVER automatically an axiom or proof: strict verification reports every
//!   unproved `trust` site, missing proof, unknown result, timeout, or unavailable backend
//!   explicitly as `ProofStatus::Unverified(...)` and never marks it verified.

use std::collections::{BTreeMap, HashMap};

use zil_base::{Fingerprint, FingerprintBuilder, Span};
use zil_syntax::ast;

use crate::effective_sig::EffectiveModuleSignature;

/// A single modifiable storage range declared on a public function via `with` contracts
/// or exclusive borrow parameters (`T~`, `with @g~`, `with @g{...}`, `with self{...}`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModifiableRange {
    pub target: String,
    pub detail: String,
}

/// Public formal interface summary for a single function, sharing canonical names,
/// types, `with` contracts, modifiable ranges, and source span with the compiler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalFnSummary {
    pub name: String,
    pub param_types: Vec<String>,
    pub result_type: String,
    pub requires_trust: bool,
    pub sync_only: bool,
    pub modifiable_ranges: Vec<ModifiableRange>,
    pub read_ranges: Vec<ModifiableRange>,
    pub span: Span,
}

/// A `#spec` property anchor (`[pub] #spec [name] { ... }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalSpecEntry {
    pub name: String,
    pub public: bool,
    pub body_text: String,
    pub span: Span,
}

/// A private `#proof` anchor (`#proof [name] { ... }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalProofEntry {
    pub name: String,
    pub body_text: String,
    pub span: Span,
}

/// A named external assumption (`#spec assume <name> { ... }` or `trust extern "C" fn <name>`),
/// listed separately from verified obligations and never auto-discharged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAssumption {
    pub name: String,
    pub kind: ExternalAssumptionKind,
    pub detail: String,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalAssumptionKind {
    SpecAssume,
    TrustExtern,
}

/// A `trust` boundary (`trust { ... }` block or `with trust` function) that requires
/// verification in strict mode (`trust` is never auto-axiomatized).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustObligation {
    pub owner: String,
    pub kind: TrustObligationKind,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustObligationKind {
    TrustBlock,
    WithTrustDecl,
}

/// Fixed 0.10 formal verification interface summary for a module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalModuleInterface {
    pub module_path: String,
    pub public_functions: BTreeMap<String, FormalFnSummary>,
    pub public_specs: Vec<FormalSpecEntry>,
    pub private_specs: Vec<FormalSpecEntry>,
    pub private_proofs: Vec<FormalProofEntry>,
    pub named_external_assumptions: Vec<ExternalAssumption>,
    pub trust_obligations: Vec<TrustObligation>,
}

impl FormalModuleInterface {
    /// Deterministic fingerprint of the public formal interface:
    /// covers public functions, `with` contracts, modifiable ranges, read contracts,
    /// `pub #spec` declarations, and named external assumptions.
    ///
    /// Private `#proof` blocks and private `#spec` blocks are intentionally excluded so
    /// editing private proofs never invalidates downstream caches or changes runtime ABI.
    pub fn public_interface_fingerprint(&self) -> Fingerprint {
        let mut h = FingerprintBuilder::new();
        h.update(b"ZIL-FORMAL-IFACE-V1");
        hash_str(&mut h, &self.module_path);

        h.update(&(self.public_functions.len() as u64).to_le_bytes());
        for f in self.public_functions.values() {
            h.update(b"FN");
            hash_str(&mut h, &f.name);
            h.update(&(f.param_types.len() as u64).to_le_bytes());
            for pt in &f.param_types {
                hash_str(&mut h, pt);
            }
            hash_str(&mut h, &f.result_type);
            h.update(&[u8::from(f.requires_trust), u8::from(f.sync_only)]);
            h.update(&(f.modifiable_ranges.len() as u64).to_le_bytes());
            for mr in &f.modifiable_ranges {
                hash_str(&mut h, &mr.target);
                hash_str(&mut h, &mr.detail);
            }
            h.update(&(f.read_ranges.len() as u64).to_le_bytes());
            for rr in &f.read_ranges {
                hash_str(&mut h, &rr.target);
                hash_str(&mut h, &rr.detail);
            }
        }

        h.update(&(self.public_specs.len() as u64).to_le_bytes());
        for sp in &self.public_specs {
            h.update(b"PUBSPEC");
            hash_str(&mut h, &sp.name);
            hash_str(&mut h, &sp.body_text);
        }

        h.update(&(self.named_external_assumptions.len() as u64).to_le_bytes());
        for a in &self.named_external_assumptions {
            h.update(b"ASSUME");
            h.update(&[match a.kind {
                ExternalAssumptionKind::SpecAssume => 1,
                ExternalAssumptionKind::TrustExtern => 2,
            }]);
            hash_str(&mut h, &a.name);
            hash_str(&mut h, &a.detail);
        }

        h.digest()
    }
}

/// Verification mode for formal proof obligations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormalVerifyMode {
    /// Report unverified obligations without requiring `trust` axioms to be discharged.
    Standard,
    /// Strict verification: `trust` is never an axiom and every `#spec` and `trust`
    /// obligation must be explicitly discharged by a proof backend.
    Strict,
}

/// Explicit reason why a formal obligation was not verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnverifiedReason {
    MissingProof,
    Unknown,
    Timeout,
    BackendUnavailable,
    TrustNotAxiom,
}

/// Outcome of checking a single formal obligation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofStatus {
    Verified,
    Unverified(UnverifiedReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObligationOutcome {
    pub name: String,
    pub span: Span,
    pub status: ProofStatus,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalVerificationReport {
    pub module_path: String,
    pub mode: FormalVerifyMode,
    pub outcomes: Vec<ObligationOutcome>,
    /// Named external assumptions kept strictly separate from verified obligations.
    pub assumptions: Vec<ExternalAssumption>,
}

impl FormalVerificationReport {
    /// True only if every obligation was explicitly `ProofStatus::Verified`.
    /// Missing proofs, timeouts, unknown outcomes, unavailable backends, or unproved
    /// `trust` obligations always return `false`.
    pub fn all_verified(&self) -> bool {
        self.outcomes
            .iter()
            .all(|o| o.status == ProofStatus::Verified)
    }

    pub fn unverified(&self) -> Vec<&ObligationOutcome> {
        self.outcomes
            .iter()
            .filter(|o| o.status != ProofStatus::Verified)
            .collect()
    }
}

/// Hook for external proof backends (full Lean backend implemented separately).
pub trait FormalProofBackend {
    fn check_spec(
        &self,
        spec: &FormalSpecEntry,
        proof: &FormalProofEntry,
        iface: &FormalModuleInterface,
    ) -> ProofStatus;

    fn check_trust(
        &self,
        obligation: &TrustObligation,
        iface: &FormalModuleInterface,
    ) -> ProofStatus;
}

/// Default 0.10 backend placeholder: always reports `Unverified(BackendUnavailable)`
/// rather than silently passing.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableProofBackend;

impl FormalProofBackend for UnavailableProofBackend {
    fn check_spec(
        &self,
        _spec: &FormalSpecEntry,
        _proof: &FormalProofEntry,
        _iface: &FormalModuleInterface,
    ) -> ProofStatus {
        ProofStatus::Unverified(UnverifiedReason::BackendUnavailable)
    }

    fn check_trust(
        &self,
        _obligation: &TrustObligation,
        _iface: &FormalModuleInterface,
    ) -> ProofStatus {
        ProofStatus::Unverified(UnverifiedReason::TrustNotAxiom)
    }
}

/// Extract the 0.10 formal verification interface from a parsed module, its source text,
/// and its computed `EffectiveModuleSignature`.
pub fn extract_formal_interface(
    module_path: &str,
    ast_mod: &ast::Module,
    source_text: &str,
    eff_sig: &EffectiveModuleSignature,
) -> FormalModuleInterface {
    let mut public_functions = BTreeMap::new();
    let mut public_specs = Vec::new();
    let mut private_specs = Vec::new();
    let mut private_proofs = Vec::new();
    let mut named_external_assumptions = Vec::new();
    let mut trust_obligations = Vec::new();

    fn has_trust_contract(f: &ast::Function) -> bool {
        f.with_contract.as_ref().is_some_and(|c| {
            c.items
                .iter()
                .any(|it| matches!(it, ast::ContractItem::Trust(_)))
        })
    }

    fn has_sync_contract(f: &ast::Function) -> bool {
        f.with_contract.as_ref().is_some_and(|c| {
            c.items
                .iter()
                .any(|it| matches!(it, ast::ContractItem::Sync(_)))
        })
    }

    fn collect_type_aliases<'a>(
        items: &'a [ast::Item],
        out: &mut HashMap<&'a str, &'a ast::TypeRef>,
    ) {
        for item in items {
            match &item.kind {
                ast::ItemKind::TypeAlias(ta) => {
                    if let Some(val) = &ta.value {
                        out.insert(ta.name.as_str(), val);
                    }
                }
                ast::ItemKind::Meta(ast::MetaItem::If {
                    then_items,
                    else_items,
                    ..
                }) => {
                    collect_type_aliases(then_items, out);
                    collect_type_aliases(else_items, out);
                }
                ast::ItemKind::Meta(ast::MetaItem::For { items: sub, .. }) => {
                    collect_type_aliases(sub, out);
                }
                ast::ItemKind::Import(_)
                | ast::ItemKind::Function(_)
                | ast::ItemKind::Aggregate(_)
                | ast::ItemKind::Enum(_)
                | ast::ItemKind::Trait(_)
                | ast::ItemKind::Impl(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Meta(
                    ast::MetaItem::Spec { .. }
                    | ast::MetaItem::Proof { .. }
                    | ast::MetaItem::Emit(_),
                ) => {}
            }
        }
    }

    fn is_ast_type_exclusive_ref(
        ty: &ast::TypeRef,
        type_aliases: &HashMap<&str, &ast::TypeRef>,
        depth: usize,
    ) -> bool {
        if depth > 16 {
            return false;
        }
        if let ast::TypeKind::Ref { unique: true, .. } = &ty.kind {
            return true;
        }
        if let ast::TypeKind::Named { path, .. } = &ty.kind
            && path.len() == 1
            && let Some(rhs) = type_aliases.get(path[0].as_str())
        {
            return is_ast_type_exclusive_ref(rhs, type_aliases, depth + 1);
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn record_public_fn(
        key: String,
        f: &ast::Function,
        default_receiver: Option<&ast::Param>,
        force_requires_trust: bool,
        source_text: &str,
        eff_sig: &EffectiveModuleSignature,
        type_aliases: &HashMap<&str, &ast::TypeRef>,
        public_functions: &mut BTreeMap<String, FormalFnSummary>,
    ) {
        let (
            param_types,
            result_type,
            eff_requires_trust,
            (mut modifiable_ranges, mut read_ranges),
        ) = if let Some(ef) = eff_sig.functions.get(&key) {
            (
                ef.param_types.clone(),
                ef.result_type.clone(),
                ef.requires_trust,
                collect_access_ranges(
                    f,
                    &ef.param_names,
                    &ef.param_types,
                    &ef.param_is_exclusive_ref,
                ),
            )
        } else {
            let mut effective_params: Vec<&ast::Param> = Vec::new();
            if let Some(recv) = default_receiver
                && !f.params.iter().any(|p| p.name == "self")
            {
                effective_params.push(recv);
            }
            effective_params.extend(f.params.iter());
            let pnames: Vec<String> = effective_params.iter().map(|p| p.name.clone()).collect();
            let pts: Vec<String> = effective_params
                .iter()
                .map(|p| slice_span(source_text, p.ty.span).trim().to_string())
                .collect();
            let pexcl: Vec<bool> = effective_params
                .iter()
                .map(|p| is_ast_type_exclusive_ref(&p.ty, type_aliases, 0))
                .collect();
            let ret = f
                .return_type
                .as_ref()
                .map(|r| slice_span(source_text, r.span).trim().to_string())
                .unwrap_or_else(|| "()".to_string());
            let ranges = collect_access_ranges(f, &pnames, &pts, &pexcl);
            (pts, ret, has_trust_contract(f), ranges)
        };
        modifiable_ranges.sort();
        modifiable_ranges.dedup();
        read_ranges.sort();
        read_ranges.dedup();
        public_functions.insert(
            key.clone(),
            FormalFnSummary {
                name: key,
                param_types,
                result_type,
                requires_trust: force_requires_trust || eff_requires_trust || has_trust_contract(f),
                sync_only: has_sync_contract(f),
                modifiable_ranges,
                read_ranges,
                span: f.span,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_item(
        item: &ast::Item,
        source_text: &str,
        eff_sig: &EffectiveModuleSignature,
        type_aliases: &HashMap<&str, &ast::TypeRef>,
        public_functions: &mut BTreeMap<String, FormalFnSummary>,
        public_specs: &mut Vec<FormalSpecEntry>,
        private_specs: &mut Vec<FormalSpecEntry>,
        private_proofs: &mut Vec<FormalProofEntry>,
        named_external_assumptions: &mut Vec<ExternalAssumption>,
        trust_obligations: &mut Vec<TrustObligation>,
    ) {
        match &item.kind {
            ast::ItemKind::Function(f) => {
                if item.public {
                    record_public_fn(
                        f.name.clone(),
                        f,
                        None,
                        false,
                        source_text,
                        eff_sig,
                        type_aliases,
                        public_functions,
                    );
                }
                if has_trust_contract(f) {
                    trust_obligations.push(TrustObligation {
                        owner: f.name.clone(),
                        kind: TrustObligationKind::WithTrustDecl,
                        span: f.span,
                    });
                }
                collect_fn_trust_blocks(&f.name, &f.body, trust_obligations);
            }
            ast::ItemKind::Extern {
                abi,
                trusted,
                function,
            } => {
                if item.public {
                    record_public_fn(
                        function.name.clone(),
                        function,
                        None,
                        !*trusted,
                        source_text,
                        eff_sig,
                        type_aliases,
                        public_functions,
                    );
                }
                if *trusted {
                    named_external_assumptions.push(ExternalAssumption {
                        name: function.name.clone(),
                        kind: ExternalAssumptionKind::TrustExtern,
                        detail: format!("trust extern {abi} fn {}", function.name),
                        span: item.span,
                    });
                }
                if has_trust_contract(function) {
                    trust_obligations.push(TrustObligation {
                        owner: function.name.clone(),
                        kind: TrustObligationKind::WithTrustDecl,
                        span: function.span,
                    });
                }
            }
            ast::ItemKind::Meta(ast::MetaItem::Spec {
                name,
                assume,
                body,
                span,
            }) => {
                let body_text = slice_span(source_text, body.span);
                if *assume {
                    let label = name
                        .clone()
                        .unwrap_or_else(|| format!("assume#{}", named_external_assumptions.len()));
                    named_external_assumptions.push(ExternalAssumption {
                        name: label,
                        kind: ExternalAssumptionKind::SpecAssume,
                        detail: body_text,
                        span: *span,
                    });
                } else {
                    let label = name.clone().unwrap_or_else(|| {
                        if item.public {
                            format!("pub_spec#{}", public_specs.len())
                        } else {
                            format!("priv_spec#{}", private_specs.len())
                        }
                    });
                    let entry = FormalSpecEntry {
                        name: label,
                        public: item.public,
                        body_text,
                        span: *span,
                    };
                    if item.public {
                        public_specs.push(entry);
                    } else {
                        private_specs.push(entry);
                    }
                }
            }
            ast::ItemKind::Meta(ast::MetaItem::Proof { name, body, span }) => {
                let body_text = slice_span(source_text, body.span);
                let label = name
                    .clone()
                    .unwrap_or_else(|| format!("proof#{}", private_proofs.len()));
                private_proofs.push(FormalProofEntry {
                    name: label,
                    body_text,
                    span: *span,
                });
            }
            ast::ItemKind::Aggregate(a) => {
                for field in &a.fields {
                    if let Some(def) = &field.default {
                        let owner = format!("{}::{}", a.name, field.name);
                        collect_expr_trust_blocks(&owner, def, trust_obligations);
                    }
                }
                for m in &a.methods {
                    match &m.kind {
                        ast::ItemKind::Function(f) => {
                            let owner = format!("{}::{}", a.name, f.name);
                            if m.public {
                                record_public_fn(
                                    owner.clone(),
                                    f,
                                    None,
                                    false,
                                    source_text,
                                    eff_sig,
                                    type_aliases,
                                    public_functions,
                                );
                            }
                            if has_trust_contract(f) {
                                trust_obligations.push(TrustObligation {
                                    owner: owner.clone(),
                                    kind: TrustObligationKind::WithTrustDecl,
                                    span: f.span,
                                });
                            }
                            collect_fn_trust_blocks(&owner, &f.body, trust_obligations);
                        }
                        ast::ItemKind::Const(c) => {
                            if let Some(val) = &c.value {
                                let owner = format!("{}::{}", a.name, c.name);
                                collect_expr_trust_blocks(&owner, val, trust_obligations);
                            }
                        }
                        ast::ItemKind::Import(_)
                        | ast::ItemKind::Aggregate(_)
                        | ast::ItemKind::Enum(_)
                        | ast::ItemKind::Trait(_)
                        | ast::ItemKind::Impl(_)
                        | ast::ItemKind::TypeAlias(_)
                        | ast::ItemKind::Extern { .. }
                        | ast::ItemKind::Meta(_) => {}
                    }
                }
            }
            ast::ItemKind::Enum(e) => {
                for v in &e.variants {
                    if let ast::VariantFields::Record(fields) = &v.fields {
                        for field in fields {
                            if let Some(def) = &field.default {
                                let owner = format!("{}::{}::{}", e.name, v.name, field.name);
                                collect_expr_trust_blocks(&owner, def, trust_obligations);
                            }
                        }
                    }
                }
            }
            ast::ItemKind::Const(c) => {
                if let Some(val) = &c.value {
                    collect_expr_trust_blocks(&c.name, val, trust_obligations);
                }
            }
            ast::ItemKind::Trait(tr) => {
                for m in &tr.members {
                    match &m.kind {
                        ast::ItemKind::Function(f) => {
                            let owner = format!("{}::{}", tr.name, f.name);
                            if item.public {
                                record_public_fn(
                                    owner.clone(),
                                    f,
                                    None,
                                    false,
                                    source_text,
                                    eff_sig,
                                    type_aliases,
                                    public_functions,
                                );
                            }
                            if has_trust_contract(f) {
                                trust_obligations.push(TrustObligation {
                                    owner: owner.clone(),
                                    kind: TrustObligationKind::WithTrustDecl,
                                    span: f.span,
                                });
                            }
                            collect_fn_trust_blocks(&owner, &f.body, trust_obligations);
                        }
                        ast::ItemKind::Const(c) => {
                            if let Some(val) = &c.value {
                                let owner = format!("{}::{}", tr.name, c.name);
                                collect_expr_trust_blocks(&owner, val, trust_obligations);
                            }
                        }
                        ast::ItemKind::Import(_)
                        | ast::ItemKind::Aggregate(_)
                        | ast::ItemKind::Enum(_)
                        | ast::ItemKind::Trait(_)
                        | ast::ItemKind::Impl(_)
                        | ast::ItemKind::TypeAlias(_)
                        | ast::ItemKind::Extern { .. }
                        | ast::ItemKind::Meta(_) => {}
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                let target_txt = slice_span(source_text, imp.target.span).trim().to_string();
                let prefix = match &imp.trait_type {
                    Some(tr) => {
                        let tr_txt = slice_span(source_text, tr.span).trim().to_string();
                        format!("<{target_txt} as {tr_txt}>")
                    }
                    None => target_txt,
                };
                for m in &imp.members {
                    match &m.kind {
                        ast::ItemKind::Function(f) => {
                            let owner = format!("{prefix}::{}", f.name);
                            if m.public {
                                record_public_fn(
                                    owner.clone(),
                                    f,
                                    imp.receiver_default.as_ref(),
                                    false,
                                    source_text,
                                    eff_sig,
                                    type_aliases,
                                    public_functions,
                                );
                            }
                            if has_trust_contract(f) {
                                trust_obligations.push(TrustObligation {
                                    owner: owner.clone(),
                                    kind: TrustObligationKind::WithTrustDecl,
                                    span: f.span,
                                });
                            }
                            collect_fn_trust_blocks(&owner, &f.body, trust_obligations);
                        }
                        ast::ItemKind::Const(c) => {
                            if let Some(val) = &c.value {
                                let owner = format!("{prefix}::{}", c.name);
                                collect_expr_trust_blocks(&owner, val, trust_obligations);
                            }
                        }
                        ast::ItemKind::Import(_)
                        | ast::ItemKind::Aggregate(_)
                        | ast::ItemKind::Enum(_)
                        | ast::ItemKind::Trait(_)
                        | ast::ItemKind::Impl(_)
                        | ast::ItemKind::TypeAlias(_)
                        | ast::ItemKind::Extern { .. }
                        | ast::ItemKind::Meta(_) => {}
                    }
                }
            }
            ast::ItemKind::Meta(ast::MetaItem::If {
                condition,
                then_items,
                else_items,
            }) => {
                collect_expr_trust_blocks("#if", condition, trust_obligations);
                for sub in then_items.iter().chain(else_items.iter()) {
                    visit_item(
                        sub,
                        source_text,
                        eff_sig,
                        type_aliases,
                        public_functions,
                        public_specs,
                        private_specs,
                        private_proofs,
                        named_external_assumptions,
                        trust_obligations,
                    );
                }
            }
            ast::ItemKind::Meta(ast::MetaItem::For {
                iterable, items, ..
            }) => {
                collect_expr_trust_blocks("#for", iterable, trust_obligations);
                for sub in items {
                    visit_item(
                        sub,
                        source_text,
                        eff_sig,
                        type_aliases,
                        public_functions,
                        public_specs,
                        private_specs,
                        private_proofs,
                        named_external_assumptions,
                        trust_obligations,
                    );
                }
            }
            ast::ItemKind::Meta(ast::MetaItem::Emit(expr)) => {
                collect_expr_trust_blocks("#emit", expr, trust_obligations);
            }
            ast::ItemKind::Import(_) | ast::ItemKind::TypeAlias(_) => {}
        }
    }

    let mut type_aliases: HashMap<&str, &ast::TypeRef> = HashMap::new();
    collect_type_aliases(&ast_mod.items, &mut type_aliases);

    for item in &ast_mod.items {
        visit_item(
            item,
            source_text,
            eff_sig,
            &type_aliases,
            &mut public_functions,
            &mut public_specs,
            &mut private_specs,
            &mut private_proofs,
            &mut named_external_assumptions,
            &mut trust_obligations,
        );
    }

    FormalModuleInterface {
        module_path: module_path.to_string(),
        public_functions,
        public_specs,
        private_specs,
        private_proofs,
        named_external_assumptions,
        trust_obligations,
    }
}

/// Evaluate all formal obligations in `iface` using `backend` under `mode`.
pub fn verify_formal_interface(
    iface: &FormalModuleInterface,
    mode: FormalVerifyMode,
    backend: &dyn FormalProofBackend,
) -> FormalVerificationReport {
    let mut outcomes = Vec::new();
    let all_specs = iface.public_specs.iter().chain(iface.private_specs.iter());

    for spec in all_specs {
        let matched = iface.private_proofs.iter().find(|p| p.name == spec.name);
        let (status, detail) = match matched {
            None => (
                ProofStatus::Unverified(UnverifiedReason::MissingProof),
                format!(
                    "no matching `#proof {}` found for `#spec {}`",
                    spec.name, spec.name
                ),
            ),
            Some(proof) => {
                let st = backend.check_spec(spec, proof, iface);
                let msg = match st {
                    ProofStatus::Verified => format!("spec `{}` verified", spec.name),
                    ProofStatus::Unverified(reason) => {
                        format!("spec `{}` unverified ({reason:?})", spec.name)
                    }
                };
                (st, msg)
            }
        };
        outcomes.push(ObligationOutcome {
            name: spec.name.clone(),
            span: spec.span,
            status,
            detail,
        });
    }

    if mode == FormalVerifyMode::Strict {
        for ob in &iface.trust_obligations {
            let st = backend.check_trust(ob, iface);
            let detail = match st {
                ProofStatus::Verified => format!("trust obligation `{}` verified", ob.owner),
                ProofStatus::Unverified(reason) => format!(
                    "trust obligation `{}` ({:?}) is not an axiom and remains unverified ({reason:?})",
                    ob.owner, ob.kind
                ),
            };
            outcomes.push(ObligationOutcome {
                name: ob.owner.clone(),
                span: ob.span,
                status: st,
                detail,
            });
        }
    }

    FormalVerificationReport {
        module_path: iface.module_path.clone(),
        mode,
        outcomes,
        assumptions: iface.named_external_assumptions.clone(),
    }
}

fn collect_access_ranges(
    f: &ast::Function,
    param_names: &[String],
    param_types: &[String],
    param_is_exclusive_ref: &[bool],
) -> (Vec<ModifiableRange>, Vec<ModifiableRange>) {
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    for ((pname, pty), &is_excl) in param_names
        .iter()
        .zip(param_types.iter())
        .zip(param_is_exclusive_ref.iter())
    {
        if is_excl {
            writes.push(ModifiableRange {
                target: format!("param:{pname}"),
                detail: pty.clone(),
            });
        }
    }
    if let Some(c) = &f.with_contract {
        for item in &c.items {
            if let ast::ContractItem::Access(acc) = item {
                let target = match &acc.scope {
                    ast::AccessTarget::Scope(sr) => format!("@{}", sr.path.join(".")),
                    ast::AccessTarget::SelfReceiver => "self".to_string(),
                };
                match &acc.mode {
                    ast::AccessMode::Read => reads.push(ModifiableRange {
                        target,
                        detail: "read_all".to_string(),
                    }),
                    ast::AccessMode::Write => writes.push(ModifiableRange {
                        target,
                        detail: "write_all".to_string(),
                    }),
                    ast::AccessMode::Fields(fields) => {
                        for fa in fields {
                            match fa {
                                ast::FieldAccess::Place(_) => writes.push(ModifiableRange {
                                    target: target.clone(),
                                    detail: "place".to_string(),
                                }),
                                ast::FieldAccess::Field {
                                    path,
                                    wildcard,
                                    unique: true,
                                    ..
                                } => writes.push(ModifiableRange {
                                    target: target.clone(),
                                    detail: if *wildcard {
                                        "write:*".to_string()
                                    } else {
                                        format!("write:{}", path.join("."))
                                    },
                                }),
                                ast::FieldAccess::Field {
                                    path,
                                    wildcard,
                                    unique: false,
                                    ..
                                } => reads.push(ModifiableRange {
                                    target: target.clone(),
                                    detail: if *wildcard {
                                        "read:*".to_string()
                                    } else {
                                        format!("read:{}", path.join("."))
                                    },
                                }),
                            }
                        }
                    }
                }
            }
        }
    }
    (writes, reads)
}

fn collect_fn_trust_blocks(owner: &str, body: &ast::FunctionBody, out: &mut Vec<TrustObligation>) {
    match body {
        ast::FunctionBody::Block(b) => collect_block_trust_blocks(owner, b, out),
        ast::FunctionBody::Expression(e) => collect_expr_trust_blocks(owner, e, out),
        ast::FunctionBody::Declaration => {}
    }
}

fn collect_block_trust_blocks(owner: &str, b: &ast::Block, out: &mut Vec<TrustObligation>) {
    for stmt in &b.statements {
        match &stmt.kind {
            ast::StmtKind::Binding { value, .. } => collect_expr_trust_blocks(owner, value, out),
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::CoalesceAssign { target, value }
            | ast::StmtKind::XorAssign { target, value } => {
                collect_expr_trust_blocks(owner, target, out);
                collect_expr_trust_blocks(owner, value, out);
            }
            ast::StmtKind::Expression { expr, .. } | ast::StmtKind::Discard(expr) => {
                collect_expr_trust_blocks(owner, expr, out);
            }
            ast::StmtKind::Defer(body) => collect_block_trust_blocks(owner, body, out),
            ast::StmtKind::Empty => {}
            ast::StmtKind::Meta(ms) => match ms {
                ast::MetaStatement::If {
                    condition,
                    then_body,
                    else_body,
                } => {
                    collect_expr_trust_blocks(owner, condition, out);
                    collect_block_trust_blocks(owner, then_body, out);
                    if let Some(eb) = else_body {
                        collect_block_trust_blocks(owner, eb, out);
                    }
                }
                ast::MetaStatement::For { iterable, body, .. } => {
                    collect_expr_trust_blocks(owner, iterable, out);
                    collect_block_trust_blocks(owner, body, out);
                }
                ast::MetaStatement::Emit(e) => collect_expr_trust_blocks(owner, e, out),
            },
        }
    }
    if let Some(tail) = &b.tail {
        collect_expr_trust_blocks(owner, tail, out);
    }
}

fn collect_expr_trust_blocks(owner: &str, e: &ast::Expr, out: &mut Vec<TrustObligation>) {
    match &e.kind {
        ast::ExprKind::Unsafe(b) => {
            out.push(TrustObligation {
                owner: owner.to_string(),
                kind: TrustObligationKind::TrustBlock,
                span: e.span,
            });
            collect_block_trust_blocks(owner, b, out);
        }
        ast::ExprKind::Block { block, .. }
        | ast::ExprKind::Loop { body: block, .. }
        | ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::SerialBlock { body: block, .. }
        | ast::ExprKind::MetaBlock { block, .. } => {
            collect_block_trust_blocks(owner, block, out);
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            match condition.as_ref() {
                ast::Condition::Expression(c) => collect_expr_trust_blocks(owner, c, out),
                ast::Condition::Let { value, .. } => collect_expr_trust_blocks(owner, value, out),
            }
            collect_block_trust_blocks(owner, then_body, out);
            if let Some(eb) = else_body {
                collect_expr_trust_blocks(owner, eb, out);
            }
        }
        ast::ExprKind::While {
            condition, body, ..
        } => {
            match condition.as_ref() {
                ast::Condition::Expression(c) => collect_expr_trust_blocks(owner, c, out),
                ast::Condition::Let { value, .. } => collect_expr_trust_blocks(owner, value, out),
            }
            collect_block_trust_blocks(owner, body, out);
        }
        ast::ExprKind::For { iterable, body, .. } => {
            collect_expr_trust_blocks(owner, iterable, out);
            collect_block_trust_blocks(owner, body, out);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_expr_trust_blocks(owner, value, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_trust_blocks(owner, g, out);
                }
                collect_expr_trust_blocks(owner, &arm.body, out);
            }
        }
        ast::ExprKind::Select { arms } => {
            for arm in arms {
                collect_expr_trust_blocks(owner, &arm.candidate, out);
                collect_expr_trust_blocks(owner, &arm.handler, out);
            }
        }
        ast::ExprKind::Closure { body, .. } => collect_expr_trust_blocks(owner, body, out),
        ast::ExprKind::Go { body, .. } => match body {
            ast::GoBody::Block(b) => collect_block_trust_blocks(owner, b, out),
            ast::GoBody::Expr(inner) => collect_expr_trust_blocks(owner, inner, out),
        },
        ast::ExprKind::Call {
            callee, arguments, ..
        } => {
            collect_expr_trust_blocks(owner, callee, out);
            for a in arguments {
                collect_expr_trust_blocks(owner, &a.value, out);
            }
        }
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        } => {
            collect_expr_trust_blocks(owner, left, out);
            collect_expr_trust_blocks(owner, right, out);
        }
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Ascribed { value: inner, .. }
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Borrow { expr: inner, .. }
        | ast::ExprKind::Deref { expr: inner }
        | ast::ExprKind::Place { expr: inner, .. }
        | ast::ExprKind::AddrOf { expr: inner, .. }
        | ast::ExprKind::Propagate { expr: inner }
        | ast::ExprKind::Member { object: inner, .. }
        | ast::ExprKind::TypeApply { callee: inner, .. }
        | ast::ExprKind::NumericCast { expr: inner, .. }
        | ast::ExprKind::MetaEval(inner)
        | ast::ExprKind::MetaSplice(inner) => collect_expr_trust_blocks(owner, inner, out),
        ast::ExprKind::Return(opt) | ast::ExprKind::Break { value: opt, .. } => {
            if let Some(v) = opt {
                collect_expr_trust_blocks(owner, v, out);
            }
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                collect_expr_trust_blocks(owner, x, out);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_expr_trust_blocks(owner, value, out);
            collect_expr_trust_blocks(owner, length, out);
        }
        ast::ExprKind::Index { object, index } => {
            collect_expr_trust_blocks(owner, object, out);
            collect_expr_trust_blocks(owner, index, out);
        }
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_trust_blocks(owner, object, out);
            if let Some(s) = start {
                collect_expr_trust_blocks(owner, s, out);
            }
            if let Some(en) = end {
                collect_expr_trust_blocks(owner, en, out);
            }
        }
        ast::ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_trust_blocks(owner, t, out);
            }
            if let Some(b) = base {
                collect_expr_trust_blocks(owner, b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_trust_blocks(owner, v, out);
                }
            }
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_trust_blocks(owner, expr, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_trust_blocks(owner, &a.value, out);
                        }
                    }
                    ast::ChainStep::Index { index, .. } => {
                        collect_expr_trust_blocks(owner, index.as_ref(), out);
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_trust_blocks(owner, s.as_ref(), out);
                        }
                        if let Some(en) = end {
                            collect_expr_trust_blocks(owner, en.as_ref(), out);
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. }
                    | ast::ChainStep::Propagate { .. } => {}
                }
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

fn slice_span(src: &str, span: Span) -> String {
    src.get(span.start..span.end).unwrap_or("").to_string()
}

fn hash_str(h: &mut FingerprintBuilder, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}
