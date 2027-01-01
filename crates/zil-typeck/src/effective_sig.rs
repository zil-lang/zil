//! Cross-package effective signatures and compatibility checking (`zil_scope.md §7.3, §12`).
//!
//! An effective signature captures an exported item's explicit signature plus
//! every derived fact that downstream packages may query during type and borrow
//! checking:
//! - `Send`, `Share`, `Linear`, `Copy`, `StableAddr`, `needs_drop`, `scope_addr`
//! - type and scope parameter variance
//! - public fields borrowed by private fields, together with borrow mode (`^` vs `~`)
//! - `may_suspend` and explicit `with` contracts (including visibility-partitioned `_`
//!   and callback upper bounds)
//!
//! Modifying a library's private function bodies or private fields without changing
//! the effective signature leaves downstream borrow checking unaffected (`§12 L520`).

use std::collections::{BTreeMap, BTreeSet};

use zil_base::{Diagnostic, Fingerprint, FingerprintBuilder};
use zil_ir::body::{AdtKind, ScopeAddr};
use zil_syntax::ast;

use crate::ModuleInput;
use crate::items::{self, FnRoleSpec, Items, ModIdx};
use crate::suspend_summary::compute_program_suspend_summaries;
use crate::ty::{AdtRef, OpaqueKind, TraitRef, Ty, TyData, Types};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variance {
    Bivariant,
    Covariant,
    Contravariant,
    Invariant,
}

impl Variance {
    fn tag(self) -> u8 {
        match self {
            Variance::Bivariant => 0,
            Variance::Covariant => 1,
            Variance::Contravariant => 2,
            Variance::Invariant => 3,
        }
    }

    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Variance::Bivariant, v) | (v, Variance::Bivariant) => v,
            (a, b) if a == b => a,
            _ => Variance::Invariant,
        }
    }

    fn invert(self) -> Self {
        match self {
            Variance::Covariant => Variance::Contravariant,
            Variance::Contravariant => Variance::Covariant,
            Variance::Bivariant => Variance::Bivariant,
            Variance::Invariant => Variance::Invariant,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveReceiverContract {
    None,
    Whole,
    /// Map from visible field name (or `"_"` for the visibility partition of
    /// all non-exported fields) to `write` (`false` = shared `^`, `true` = exclusive `~`).
    Bounded(BTreeMap<String, bool>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectiveScopePerm {
    pub region: u32,
    pub read_all: bool,
    pub write_all: bool,
    pub place: bool,
    /// Sorted, deduplicated canonical field paths granted read access when `!read_all`
    /// (e.g. `["main.Node", "right"]` from `with @a{Node.right^}`).
    pub read_fields: Vec<Vec<String>>,
    /// Sorted, deduplicated canonical field paths granted exclusive write when `!write_all`
    /// (e.g. `["main.Node", "left"]` from `with @a{Node.left~}`).
    pub write_fields: Vec<Vec<String>>,
}

impl From<&zil_ir::body::ScopeAccessContract> for EffectiveScopePerm {
    fn from(sc: &zil_ir::body::ScopeAccessContract) -> Self {
        Self {
            region: sc.scope_region,
            read_all: sc.read_all,
            write_all: sc.write_all,
            place: sc.place,
            read_fields: sc.read_fields.clone(),
            write_fields: sc.write_fields.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveCallbackBound {
    pub param_index: usize,
    pub scope_perms: Vec<EffectiveScopePerm>,
    pub sync_only: bool,
    pub requires_trust: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveAdtSig {
    pub name: String,
    pub is_send: bool,
    pub is_share: bool,
    pub is_linear: bool,
    pub is_copy: bool,
    pub is_stable_addr: bool,
    pub needs_drop: bool,
    pub scope_addr: Option<ScopeAddr>,
    pub type_variances: Vec<Variance>,
    pub region_variances: Vec<Variance>,
    pub public_fields: Vec<(String, String)>,
    /// Structural canonical type-tree digests parallel to `public_fields`.
    pub public_field_type_digests: Vec<Fingerprint>,
    /// Public fields referenced as borrow sources (`T^pub_f` / `T~pub_f`) by
    /// private fields of this struct, with `true` if any private field takes an
    /// exclusive borrow (`§7.3, §12 L528–L529`).
    pub private_borrows_of_public: BTreeMap<String, bool>,
    pub drop_contracts: Vec<EffectiveScopePerm>,
    /// Pre-expanded declaration-level generic parameter bounds (`spec/traits.md §4`).
    pub generic_bounds: Vec<EffectiveGenericBound>,
    /// Optional `#[must_use]` policy with optional reason string.
    pub must_use: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffectiveSuspendCondition {
    /// Function invokes generic callable parameter at `param_index`.
    CallableParam { param_index: usize },
    /// Function invokes a non-`with sync` trait method on generic type parameter `type_param`.
    TraitMethod {
        type_param: usize,
        trait_name: String,
        method: String,
    },
}

/// Conditional or explicit domain-borrow dependency across suspension or return
/// boundaries (`spec/semantic-kernel.md §10.6`, `spec/async.md §13.3`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EffectiveDomainBorrowDep {
    /// Explicit scope region parameter `@region` whose borrow is pinned across a suspension point.
    DomainParam { region: u32 },
    /// Generic type parameter `type_param` (passed via `param_index`) whose actual value may hold
    /// a domain borrow live across a suspension/yield boundary.
    GenericParam {
        param_index: usize,
        type_param: usize,
    },
    /// Callable / closure parameter whose captures may hold a domain borrow across suspension.
    ClosureCapture { param_index: usize },
    /// Container parameter (`Vec`/`Pool`/`Cell`/`Slice`/`Array`/`Mutex`) whose elements may hold
    /// a domain borrow live across suspension.
    ContainerParam { param_index: usize },
    /// Ordinary borrow parameter (`T^`/`T~`) held live across suspension.
    BorrowParam { param_index: usize },
    /// Dynamic trait / dynamic callable slot parameter whose erased receiver/captures may hold
    /// a domain borrow live across suspension.
    DynSlot { param_index: usize },
    /// Opaque return (`-> #Trait` / `-> #Fn...`) that may retain a domain borrow across suspension/return.
    OpaqueReturn { from_param: Option<usize> },
    /// Return value or error payload that may retain a domain borrow derived from `param_index`.
    ResultPayload { param_index: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffectiveCallableKind {
    /// Consuming `Fn(...)` — least restrictive on callers, least capable on returns.
    Once,
    /// Exclusive `Fn~(...)` — intermediate capability.
    Mut,
    /// Shared `Fn^(...)` — most restrictive on callers, most capable on returns.
    Shared,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveCallableBound {
    pub kind: EffectiveCallableKind,
    pub params: Vec<String>,
    pub param_type_digests: Vec<Fingerprint>,
    pub result: String,
    pub result_type_digest: Fingerprint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveGenericBound {
    pub copy: bool,
    pub maybe_linear: bool,
    pub send: bool,
    pub share: bool,
    pub const_ty: Option<String>,
    pub const_ty_digest: Option<Fingerprint>,
    pub callable: Option<EffectiveCallableBound>,
    /// Canonical trait bounds (sorted and deduplicated, module-qualified).
    pub traits: Vec<String>,
    /// Sorted structural digests of canonical trait bounds.
    pub trait_digests: Vec<Fingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveFnSig {
    pub name: String,
    pub type_params: usize,
    pub region_params: usize,
    pub param_names: Vec<String>,
    pub param_types: Vec<String>,
    pub param_type_digests: Vec<Fingerprint>,
    pub param_is_exclusive_ref: Vec<bool>,
    pub result_type: String,
    pub result_type_digest: Fingerprint,
    /// Positional generic parameter bounds (covering both named `<T: ...>` and anonymous `#Trait`).
    pub generic_bounds: Vec<EffectiveGenericBound>,
    /// Declared capability bounds for opaque `#Trait` / `#Fn...` return types.
    pub opaque_return_bounds: Option<EffectiveGenericBound>,
    pub receiver_contract: EffectiveReceiverContract,
    pub scope_contracts: Vec<EffectiveScopePerm>,
    pub callback_bounds: Vec<EffectiveCallbackBound>,
    pub may_suspend: bool,
    pub requires_trust: bool,
    /// Conditional suspension dependencies on generic parameters (`spec/async.md §3.2`).
    pub suspend_conditions: Vec<EffectiveSuspendCondition>,
    /// Explicit and conditional domain-borrow dependencies across suspension/return boundaries
    /// (`spec/semantic-kernel.md §10.6`, `spec/async.md §13.3`).
    pub domain_borrow_deps: Vec<EffectiveDomainBorrowDep>,
    /// Optional `#[must_use]` policy with optional reason string.
    pub must_use: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveTraitSig {
    pub name: String,
    /// Map from trait method name to `sync_only` (`with sync`) contract bit.
    pub method_sync_only: BTreeMap<String, bool>,
    /// Map from trait method name to `requires_trust` (`with trust`) contract bit.
    pub method_requires_trust: BTreeMap<String, bool>,
    /// Map from trait method name to declared `with @...` scope contracts.
    pub method_scope_contracts: BTreeMap<String, Vec<EffectiveScopePerm>>,
    /// Map from trait method name to optional `#[must_use]` policy.
    pub method_must_use: BTreeMap<String, Option<Option<String>>>,
    /// Map from trait method name to canonical resolved parameter types (display).
    pub method_param_types: BTreeMap<String, Vec<String>>,
    /// Map from trait method name to structural canonical parameter type digests.
    pub method_param_type_digests: BTreeMap<String, Vec<Fingerprint>>,
    /// Map from trait method name to canonical resolved result type (display).
    pub method_result_types: BTreeMap<String, String>,
    /// Map from trait method name to structural canonical result type digest.
    pub method_result_type_digests: BTreeMap<String, Fingerprint>,
}

/// Compiler-resolved declaration signature keyed by AST declaration span
/// `(span.start, span.end)` for the single-source-of-truth formal interface
/// extractor (free functions, inherent/generic impls, trait methods, trait impls,
/// and externs). Excluded from `EffectiveModuleSignature`'s `PartialEq` and
/// `fingerprint()` so cross-package signatures remain span-invariant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDeclSig {
    pub canonical_name: String,
    pub param_names: Vec<String>,
    pub param_types: Vec<String>,
    pub param_type_digests: Vec<Fingerprint>,
    pub param_is_exclusive_ref: Vec<bool>,
    pub result_type: String,
    pub result_type_digest: Fingerprint,
    pub requires_trust: bool,
    pub is_public_trait_impl: bool,
}

#[derive(Clone, Debug, Eq)]
pub struct EffectiveModuleSignature {
    pub module_path: String,
    pub adts: BTreeMap<String, EffectiveAdtSig>,
    pub functions: BTreeMap<String, EffectiveFnSig>,
    pub traits: BTreeMap<String, EffectiveTraitSig>,
    /// Span-keyed resolved declaration signatures `(fn_span.start, fn_span.end)`.
    pub resolved_decls: BTreeMap<(usize, usize), ResolvedDeclSig>,
}

impl PartialEq for EffectiveModuleSignature {
    fn eq(&self, other: &Self) -> bool {
        self.module_path == other.module_path
            && self.adts == other.adts
            && self.functions == other.functions
            && self.traits == other.traits
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveSigBreak {
    RemovedItem {
        item: String,
    },
    LostCapability {
        item: String,
        capability: &'static str,
    },
    GainedObligation {
        item: String,
        obligation: &'static str,
    },
    ChangedPrivateBorrowOfPublic {
        adt: String,
        field: String,
        old_exclusive: Option<bool>,
        new_exclusive: Option<bool>,
    },
    ChangedVariance {
        adt: String,
        param_index: usize,
    },
    ExpandedContract {
        item: String,
        detail: String,
    },
    NarrowedCallbackUpperBound {
        item: String,
        param_index: usize,
        detail: String,
    },
    GainedMaySuspend {
        item: String,
    },
    GainedSuspendCondition {
        item: String,
        condition: EffectiveSuspendCondition,
    },
    GainedDomainBorrowDep {
        item: String,
        dep: EffectiveDomainBorrowDep,
    },
    SignatureMismatch {
        item: String,
        detail: String,
    },
}

fn hash_str(h: &mut FingerprintBuilder, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

impl EffectiveModuleSignature {
    /// Deterministic SHA-256 fingerprint of this module's effective signature.
    /// Invariant to private function body edits and private field edits that
    /// preserve all derived facts (`zil_scope.md §7.3, §12 L520`).
    pub fn fingerprint(&self) -> Fingerprint {
        let mut h = FingerprintBuilder::new();
        h.update(b"zil-effective-sig-v2\0");
        hash_str(&mut h, &self.module_path);
        let hash_generic_bound = |h: &mut FingerprintBuilder, gb: &EffectiveGenericBound| {
            h.update(&[
                u8::from(gb.copy),
                u8::from(gb.maybe_linear),
                u8::from(gb.send),
                u8::from(gb.share),
            ]);
            match &gb.const_ty_digest {
                None => h.update(&[0]),
                Some(ct) => {
                    h.update(&[1]);
                    h.update(&ct.0);
                }
            }
            match &gb.callable {
                None => h.update(&[0]),
                Some(cb) => {
                    h.update(&[1]);
                    let kind_tag = match cb.kind {
                        EffectiveCallableKind::Once => 0u8,
                        EffectiveCallableKind::Mut => 1u8,
                        EffectiveCallableKind::Shared => 2u8,
                    };
                    h.update(&[kind_tag]);
                    h.update(&(cb.param_type_digests.len() as u64).to_le_bytes());
                    for cp in &cb.param_type_digests {
                        h.update(&cp.0);
                    }
                    h.update(&cb.result_type_digest.0);
                }
            }
            h.update(&(gb.trait_digests.len() as u64).to_le_bytes());
            for tr in &gb.trait_digests {
                h.update(&tr.0);
            }
        };
        let hash_scope_perm = |h: &mut FingerprintBuilder, c: &EffectiveScopePerm| {
            h.update(&c.region.to_le_bytes());
            h.update(&[
                u8::from(c.read_all),
                u8::from(c.write_all),
                u8::from(c.place),
            ]);
            h.update(&(c.read_fields.len() as u64).to_le_bytes());
            for path in &c.read_fields {
                h.update(&(path.len() as u64).to_le_bytes());
                for seg in path {
                    hash_str(h, seg);
                }
            }
            h.update(&(c.write_fields.len() as u64).to_le_bytes());
            for path in &c.write_fields {
                h.update(&(path.len() as u64).to_le_bytes());
                for seg in path {
                    hash_str(h, seg);
                }
            }
        };
        let hash_must_use = |h: &mut FingerprintBuilder, mu: &Option<Option<String>>| match mu {
            None => h.update(&[0]),
            Some(None) => h.update(&[1]),
            Some(Some(reason)) => {
                h.update(&[2]);
                hash_str(h, reason);
            }
        };
        h.update(&(self.adts.len() as u64).to_le_bytes());
        for adt in self.adts.values() {
            h.update(b"ADT");
            hash_str(&mut h, &adt.name);
            h.update(&[
                u8::from(adt.is_send),
                u8::from(adt.is_share),
                u8::from(adt.is_linear),
                u8::from(adt.is_copy),
                u8::from(adt.is_stable_addr),
                u8::from(adt.needs_drop),
                match adt.scope_addr {
                    None => 0,
                    Some(ScopeAddr::Native) => 1,
                    Some(ScopeAddr::U32) => 2,
                    Some(ScopeAddr::U16) => 3,
                },
            ]);
            h.update(&(adt.type_variances.len() as u64).to_le_bytes());
            for v in &adt.type_variances {
                h.update(&[v.tag()]);
            }
            h.update(&(adt.region_variances.len() as u64).to_le_bytes());
            for v in &adt.region_variances {
                h.update(&[v.tag()]);
            }
            h.update(&(adt.public_fields.len() as u64).to_le_bytes());
            for ((fname, _), fdig) in adt
                .public_fields
                .iter()
                .zip(adt.public_field_type_digests.iter())
            {
                hash_str(&mut h, fname);
                h.update(&fdig.0);
            }
            h.update(&(adt.private_borrows_of_public.len() as u64).to_le_bytes());
            for (fname, &excl) in &adt.private_borrows_of_public {
                hash_str(&mut h, fname);
                h.update(&[u8::from(excl)]);
            }
            h.update(&(adt.drop_contracts.len() as u64).to_le_bytes());
            for c in &adt.drop_contracts {
                hash_scope_perm(&mut h, c);
            }
            h.update(&(adt.generic_bounds.len() as u64).to_le_bytes());
            for gb in &adt.generic_bounds {
                hash_generic_bound(&mut h, gb);
            }
            hash_must_use(&mut h, &adt.must_use);
        }
        h.update(&(self.functions.len() as u64).to_le_bytes());
        for func in self.functions.values() {
            h.update(b"FN");
            hash_str(&mut h, &func.name);
            h.update(&(func.type_params as u64).to_le_bytes());
            h.update(&(func.region_params as u64).to_le_bytes());
            h.update(&(func.param_type_digests.len() as u64).to_le_bytes());
            for pd in &func.param_type_digests {
                h.update(&pd.0);
            }
            h.update(&func.result_type_digest.0);
            h.update(&(func.generic_bounds.len() as u64).to_le_bytes());
            for gb in &func.generic_bounds {
                hash_generic_bound(&mut h, gb);
            }
            match &func.opaque_return_bounds {
                None => h.update(&[0]),
                Some(gb) => {
                    h.update(&[1]);
                    hash_generic_bound(&mut h, gb);
                }
            }
            match &func.receiver_contract {
                EffectiveReceiverContract::None => h.update(&[0]),
                EffectiveReceiverContract::Whole => h.update(&[1]),
                EffectiveReceiverContract::Bounded(map) => {
                    h.update(&[2]);
                    h.update(&(map.len() as u64).to_le_bytes());
                    for (k, &w) in map {
                        hash_str(&mut h, k);
                        h.update(&[u8::from(w)]);
                    }
                }
            }
            h.update(&(func.scope_contracts.len() as u64).to_le_bytes());
            for c in &func.scope_contracts {
                hash_scope_perm(&mut h, c);
            }
            h.update(&(func.callback_bounds.len() as u64).to_le_bytes());
            for cb in &func.callback_bounds {
                h.update(&(cb.param_index as u64).to_le_bytes());
                h.update(&[u8::from(cb.sync_only), u8::from(cb.requires_trust)]);
                h.update(&(cb.scope_perms.len() as u64).to_le_bytes());
                for sp in &cb.scope_perms {
                    hash_scope_perm(&mut h, sp);
                }
            }
            h.update(&[u8::from(func.may_suspend), u8::from(func.requires_trust)]);
            h.update(&(func.suspend_conditions.len() as u64).to_le_bytes());
            for cond in &func.suspend_conditions {
                match cond {
                    EffectiveSuspendCondition::CallableParam { param_index } => {
                        h.update(&[0]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                    EffectiveSuspendCondition::TraitMethod {
                        type_param,
                        trait_name,
                        method,
                    } => {
                        h.update(&[1]);
                        h.update(&(*type_param as u64).to_le_bytes());
                        hash_str(&mut h, trait_name);
                        hash_str(&mut h, method);
                    }
                }
            }
            h.update(&(func.domain_borrow_deps.len() as u64).to_le_bytes());
            for dep in &func.domain_borrow_deps {
                match dep {
                    EffectiveDomainBorrowDep::DomainParam { region } => {
                        h.update(&[0]);
                        h.update(&region.to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::GenericParam {
                        param_index,
                        type_param,
                    } => {
                        h.update(&[1]);
                        h.update(&(*param_index as u64).to_le_bytes());
                        h.update(&(*type_param as u64).to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::ClosureCapture { param_index } => {
                        h.update(&[2]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::ContainerParam { param_index } => {
                        h.update(&[3]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::BorrowParam { param_index } => {
                        h.update(&[4]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::DynSlot { param_index } => {
                        h.update(&[5]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                    EffectiveDomainBorrowDep::OpaqueReturn { from_param } => {
                        h.update(&[6]);
                        match from_param {
                            None => h.update(&[0]),
                            Some(pi) => {
                                h.update(&[1]);
                                h.update(&(*pi as u64).to_le_bytes());
                            }
                        }
                    }
                    EffectiveDomainBorrowDep::ResultPayload { param_index } => {
                        h.update(&[7]);
                        h.update(&(*param_index as u64).to_le_bytes());
                    }
                }
            }
            hash_must_use(&mut h, &func.must_use);
        }
        h.update(&(self.traits.len() as u64).to_le_bytes());
        for tr in self.traits.values() {
            h.update(b"TR");
            hash_str(&mut h, &tr.name);
            h.update(&(tr.method_sync_only.len() as u64).to_le_bytes());
            for (mname, &sync_only) in &tr.method_sync_only {
                hash_str(&mut h, mname);
                h.update(&[u8::from(sync_only)]);
            }
            h.update(&(tr.method_requires_trust.len() as u64).to_le_bytes());
            for (mname, &requires_trust) in &tr.method_requires_trust {
                hash_str(&mut h, mname);
                h.update(&[u8::from(requires_trust)]);
            }
            h.update(&(tr.method_scope_contracts.len() as u64).to_le_bytes());
            for (mname, perms) in &tr.method_scope_contracts {
                hash_str(&mut h, mname);
                h.update(&(perms.len() as u64).to_le_bytes());
                for c in perms {
                    hash_scope_perm(&mut h, c);
                }
            }
            h.update(&(tr.method_must_use.len() as u64).to_le_bytes());
            for (mname, mu) in &tr.method_must_use {
                hash_str(&mut h, mname);
                hash_must_use(&mut h, mu);
            }
            h.update(&(tr.method_param_type_digests.len() as u64).to_le_bytes());
            for (mname, pds) in &tr.method_param_type_digests {
                hash_str(&mut h, mname);
                h.update(&(pds.len() as u64).to_le_bytes());
                for pd in pds {
                    h.update(&pd.0);
                }
            }
            h.update(&(tr.method_result_type_digests.len() as u64).to_le_bytes());
            for (mname, rdig) in &tr.method_result_type_digests {
                hash_str(&mut h, mname);
                h.update(&rdig.0);
            }
        }
        h.digest()
    }
}

/// Extracts the cross-package effective signature for module `target_idx`.
pub fn extract_effective_signature(
    modules: &[ModuleInput<'_>],
    target_idx: usize,
    _target_src: &str,
) -> Result<EffectiveModuleSignature, Vec<Diagnostic>> {
    let mut types = Types::default();
    let mut diags = Vec::new();
    let collected = items::collect_program(modules, &mut types, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    let target = &modules[target_idx];
    let target_mid = ModIdx(target_idx as u32);
    let summaries = compute_program_suspend_summaries(modules);
    let susp = &summaries[target_idx];

    // Collect public ADT names and public-field sets from the AST so we can scan
    // private fields for sibling borrows of public fields (`§12 L528–L529`).
    let mut pub_adts: BTreeSet<String> = BTreeSet::new();
    let mut ast_private_borrows: BTreeMap<String, BTreeMap<String, bool>> = BTreeMap::new();
    let mut pub_fn_asts: std::collections::HashMap<zil_base::Span, &ast::Function> =
        std::collections::HashMap::new();
    for item in &target.ast.items {
        match &item.kind {
            ast::ItemKind::Aggregate(agg) if item.public => {
                pub_adts.insert(agg.name.clone());
                let pub_fields: BTreeSet<&str> = agg
                    .fields
                    .iter()
                    .filter(|f| f.public)
                    .map(|f| f.name.as_str())
                    .collect();
                let mut borrows: BTreeMap<String, bool> = BTreeMap::new();
                for f in &agg.fields {
                    if !f.public {
                        collect_sibling_borrows_in_type(&f.ty, &pub_fields, &mut borrows);
                    }
                }
                ast_private_borrows.insert(agg.name.clone(), borrows);
                for m in &agg.methods {
                    if m.public
                        && let ast::ItemKind::Function(f) = &m.kind
                    {
                        pub_fn_asts.insert(f.span, f);
                    }
                }
            }
            ast::ItemKind::Enum(en) if item.public => {
                pub_adts.insert(en.name.clone());
            }
            ast::ItemKind::Function(f) if item.public => {
                pub_fn_asts.insert(f.span, f);
            }
            ast::ItemKind::Impl(imp) if imp.trait_type.is_none() => {
                for member in &imp.members {
                    if member.public
                        && let ast::ItemKind::Function(f) = &member.kind
                    {
                        pub_fn_asts.insert(f.span, f);
                    }
                }
            }
            ast::ItemKind::Aggregate(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::Function(_)
            | ast::ItemKind::Impl(_)
            | ast::ItemKind::Import(_)
            | ast::ItemKind::Trait(_)
            | ast::ItemKind::TypeAlias(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Meta(_) => {}
        }
    }

    let mut adts = BTreeMap::new();
    for (idx, adt) in collected.adts.iter().enumerate() {
        if adt.module != target_mid {
            continue;
        }
        let short_name = strip_module_prefix(&adt.name, &target.path);
        if !pub_adts.contains(&short_name) {
            continue;
        }
        let adt_ref = AdtRef(idx as u32);
        let generic_args: Vec<Ty> = (0..adt.generics.len())
            .map(|i| types.intern(TyData::Param(i as u32)))
            .collect();
        let region_args: Vec<Option<u32>> = (0..adt.region_params).map(Some).collect();
        let self_ty = types.intern_adt(adt_ref, generic_args, region_args);
        let gen_infos: Vec<items::GenericInfo> = adt
            .generics
            .iter()
            .enumerate()
            .map(|(i, n)| items::GenericInfo {
                name: n.clone(),
                const_ty: None,
                copy: false,
                maybe_linear: adt.maybe_linear_params.get(i).copied().unwrap_or(false),
                send: true,
                share: true,
                callable: None,
                traits: Vec::new(),
            })
            .collect();

        let is_send = collected.is_send(self_ty, &gen_infos, &mut types);
        let is_share = collected.is_share(self_ty, &gen_infos, &mut types);
        let is_linear = collected.is_linear(self_ty, &gen_infos, &mut types);
        let is_copy = !adt.user_drop
            && !adt.is_linear
            && adt.scope_addr.is_none()
            && adt.variants.iter().all(|v| {
                v.fields
                    .iter()
                    .all(|f| ty_is_copy_simple(f.ty, &collected, &types))
            });
        let is_stable_addr = !adt.is_linear
            && (adt.scope_addr.is_some()
                || adt.variants.iter().all(|v| {
                    v.fields
                        .iter()
                        .all(|f| ty_is_stable_addr(f.ty, &collected, &types))
                }));
        let needs_drop = adt.user_drop
            || adt.scope_addr.is_some()
            || adt.variants.iter().any(|v| {
                v.fields
                    .iter()
                    .any(|f| ty_needs_drop(f.ty, &collected, &types, &mut Vec::new()))
            });

        let mut type_variances = vec![Variance::Bivariant; adt.generics.len()];
        let mut region_variances = vec![Variance::Bivariant; adt.region_params as usize];
        for v in &adt.variants {
            for f in &v.fields {
                accumulate_variances(
                    f.ty,
                    Variance::Covariant,
                    &types,
                    &mut type_variances,
                    &mut region_variances,
                );
            }
        }

        let mut public_fields = Vec::new();
        let mut public_field_type_digests = Vec::new();
        if adt.kind != AdtKind::Enum
            && let Some(v) = adt.variants.first()
        {
            for f in v.fields.iter().filter(|f| f.public) {
                let norm_fty = collected.normalize_ty(f.ty, &mut types);
                public_fields.push((
                    f.name.clone(),
                    format_ty_canonical(norm_fty, &collected, &types),
                ));
                public_field_type_digests.push(canonical_ty_digest(norm_fty, &collected, &types));
            }
        }

        let mut drop_contracts = Vec::new();
        for fdecl in &collected.fns {
            if fdecl.role == FnRoleSpec::Drop(adt_ref) {
                for clause in &fdecl.state_contracts {
                    if let zil_ir::body::StateContractClause::ScopeAccess(sc) = clause {
                        drop_contracts.push(EffectiveScopePerm::from(sc.as_ref()));
                    }
                }
            }
        }
        drop_contracts.sort();
        drop_contracts.dedup();

        let private_borrows_of_public = ast_private_borrows.remove(&short_name).unwrap_or_default();
        let generic_bounds: Vec<EffectiveGenericBound> = adt
            .generic_bounds
            .iter()
            .map(|g| extract_generic_bound(g, &collected, &mut types))
            .collect();

        adts.insert(
            short_name.clone(),
            EffectiveAdtSig {
                name: short_name,
                is_send,
                is_share,
                is_linear,
                is_copy,
                is_stable_addr,
                needs_drop,
                scope_addr: adt.scope_addr,
                type_variances,
                region_variances,
                public_fields,
                public_field_type_digests,
                private_borrows_of_public,
                drop_contracts,
                generic_bounds,
                must_use: adt.must_use.clone(),
            },
        );
    }

    // Best-effort THIR inference for type-guided dynamic-callable suspension
    // detection (`var handlers = Vec.new(); handlers.push(cb); handlers[0](1)`
    // and `handlers.pop() match { Option.Some(f) => f(1) }`) so `may_suspend`
    // matches typed THIR regardless of optional local type annotations.
    let mut thir_diags = Vec::new();
    let thir_limits = crate::Limits::default();
    let mut thir_fns: Vec<Option<std::rc::Rc<crate::thir::ThirFn>>> =
        vec![None; collected.fns.len()];
    for (i, fdecl) in collected.fns.iter().enumerate() {
        let uses_ct = fdecl
            .params
            .iter()
            .any(|p| matches!(types.data(p.ty), TyData::Type))
            || matches!(types.data(fdecl.result), TyData::Type);
        if !uses_ct {
            let res = crate::infer::infer_fn(
                &collected,
                &mut types,
                &mut thir_diags,
                &mut thir_fns,
                None,
                thir_limits,
                crate::thir::FnRef(i as u32),
            );
            thir_fns[i] = res.map(std::rc::Rc::new);
        }
    }
    let thir_uncond_susp = crate::infer::finalize::compute_thir_unconditional_dyn_suspend(
        &collected, &types, &thir_fns,
    );
    let fn_uncond_susp: Vec<bool> = collected
        .fns
        .iter()
        .enumerate()
        .map(|(i, fdecl)| {
            summaries[fdecl.module.0 as usize].may_suspend(fdecl.ast)
                || thir_uncond_susp.get(i).copied().unwrap_or(false)
        })
        .collect();
    let (_thir_fn_may_susp, cl_may_susp) =
        crate::infer::finalize::compute_may_suspend_for_cancel_with_seeds(
            &collected,
            &types,
            &thir_fns,
            &fn_uncond_susp,
            None,
        );
    let target_pub_fns: Vec<usize> = collected
        .fns
        .iter()
        .enumerate()
        .filter_map(|(fidx, fdecl)| {
            if fdecl.module == target_mid
                && fdecl.role == FnRoleSpec::Normal
                && pub_fn_asts.contains_key(&fdecl.ast.span)
            {
                Some(fidx)
            } else {
                None
            }
        })
        .collect();
    let domain_borrow_analysis = crate::domain_borrow_deps::ProgramDomainBorrowAnalysis::compute(
        &collected,
        &types,
        &thir_fns,
        &summaries,
        &fn_uncond_susp,
        &cl_may_susp,
        &target_pub_fns,
    );

    let mut functions: BTreeMap<String, EffectiveFnSig> = BTreeMap::new();
    for (fidx, fdecl) in collected.fns.iter().enumerate() {
        if fdecl.module != target_mid || fdecl.role != FnRoleSpec::Normal {
            continue;
        }
        let Some(&ast_fn) = pub_fn_asts.get(&fdecl.ast.span) else {
            continue;
        };
        let short_name = if let Some(self_ty) = fdecl.self_ty {
            let method_name = fdecl.name.rsplit("::").next().unwrap_or(&fdecl.name);
            let host_ty = strip_module_prefix(
                &format_ty_canonical(self_ty, &collected, &types),
                &target.path,
            );
            format!("{host_ty}::{method_name}")
        } else {
            strip_module_prefix(&fdecl.name, &target.path)
        };

        let param_names: Vec<String> = fdecl.params.iter().map(|p| p.name.clone()).collect();
        let norm_param_tys: Vec<Ty> = fdecl
            .params
            .iter()
            .map(|p| collected.normalize_ty(p.ty, &mut types))
            .collect();
        let param_types: Vec<String> = norm_param_tys
            .iter()
            .map(|&t| format_ty_canonical(t, &collected, &types))
            .collect();
        let param_type_digests: Vec<Fingerprint> = norm_param_tys
            .iter()
            .map(|&t| canonical_ty_digest(t, &collected, &types))
            .collect();
        let param_is_exclusive_ref: Vec<bool> = norm_param_tys
            .iter()
            .map(|&t| {
                matches!(
                    types.data(types.shallow(t)),
                    TyData::Ref { mutable: true, .. }
                )
            })
            .collect();
        let norm_result = collected.normalize_ty(fdecl.result, &mut types);
        let result_type = format_ty_canonical(norm_result, &collected, &types);
        let result_type_digest = canonical_ty_digest(norm_result, &collected, &types);
        let generic_bounds: Vec<EffectiveGenericBound> = fdecl
            .generics
            .iter()
            .map(|g| extract_generic_bound(g, &collected, &mut types))
            .collect();
        let opaque_return_bounds = match types.data(fdecl.result).clone() {
            TyData::OpaqueReturn { owner, owner_args } => collected
                .opaque_return_bounds(owner, &owner_args, &mut types)
                .map(|g| extract_generic_bound(&g, &collected, &mut types)),
            TyData::ImplCallable {
                kind,
                params,
                result,
                ..
            } => {
                let norm_ps: Vec<Ty> = params
                    .iter()
                    .map(|&p| collected.normalize_ty(p, &mut types))
                    .collect();
                let norm_r = collected.normalize_ty(result, &mut types);
                Some(EffectiveGenericBound {
                    copy: false,
                    maybe_linear: false,
                    send: false,
                    share: false,
                    const_ty: None,
                    const_ty_digest: None,
                    callable: Some(EffectiveCallableBound {
                        kind: callable_kind_rank(kind),
                        params: norm_ps
                            .iter()
                            .map(|&p| format_ty_canonical(p, &collected, &types))
                            .collect(),
                        param_type_digests: norm_ps
                            .iter()
                            .map(|&p| canonical_ty_digest(p, &collected, &types))
                            .collect(),
                        result: format_ty_canonical(norm_r, &collected, &types),
                        result_type_digest: canonical_ty_digest(norm_r, &collected, &types),
                    }),
                    traits: Vec::new(),
                    trait_digests: Vec::new(),
                })
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        };

        let receiver_contract = extract_receiver_contract(ast_fn, fdecl, &types);

        let mut scope_contracts: Vec<EffectiveScopePerm> = fdecl
            .state_contracts
            .iter()
            .filter_map(|clause| {
                if let zil_ir::body::StateContractClause::ScopeAccess(sc) = clause {
                    Some(EffectiveScopePerm::from(sc.as_ref()))
                } else {
                    None
                }
            })
            .collect();
        scope_contracts.sort();
        scope_contracts.dedup();

        let callback_bounds =
            extract_callback_bounds(ast_fn, &fdecl.region_params, &collected, target_mid, &types);
        let may_suspend =
            susp.may_suspend(ast_fn) || thir_uncond_susp.get(fidx).copied().unwrap_or(false);
        let suspend_conditions =
            extract_suspend_conditions(ast_fn, fdecl, &collected, &types, susp);
        let domain_borrow_deps = domain_borrow_analysis.deps_for_fn(
            fidx,
            fdecl,
            &collected,
            &types,
            may_suspend,
            &suspend_conditions,
        );

        functions.insert(
            short_name.clone(),
            EffectiveFnSig {
                name: short_name,
                type_params: fdecl.generics.len(),
                region_params: fdecl.region_params.len(),
                param_names,
                param_types,
                param_type_digests,
                param_is_exclusive_ref,
                result_type,
                result_type_digest,
                generic_bounds,
                opaque_return_bounds,
                receiver_contract,
                scope_contracts,
                callback_bounds,
                may_suspend,
                requires_trust: fdecl.requires_trust,
                suspend_conditions,
                domain_borrow_deps,
                must_use: fdecl.must_use.clone(),
            },
        );
    }

    let mut traits = BTreeMap::new();
    let mut resolved_decls: BTreeMap<(usize, usize), ResolvedDeclSig> = BTreeMap::new();
    for item in &target.ast.items {
        if item.public
            && let ast::ItemKind::Trait(tr) = &item.kind
        {
            let tr_lifetimes: Vec<&str> = tr
                .generics
                .iter()
                .filter(|gp| matches!(gp.kind, ast::GenericParamKind::Scope))
                .map(|gp| gp.name.as_str())
                .collect();
            let tdecl = collected.traits.iter().find(|t| {
                t.module == target_mid
                    && (t.span == item.span
                        || strip_module_prefix(&t.name, &target.path) == tr.name)
            });
            let mut method_sync_only = BTreeMap::new();
            let mut method_requires_trust = BTreeMap::new();
            let mut method_scope_contracts = BTreeMap::new();
            let mut method_must_use = BTreeMap::new();
            let mut method_param_types = BTreeMap::new();
            let mut method_param_type_digests = BTreeMap::new();
            let mut method_result_types = BTreeMap::new();
            let mut method_result_type_digests = BTreeMap::new();
            for member in &tr.members {
                if let ast::ItemKind::Function(f) = &member.kind {
                    let is_sync = f.with_contract.as_ref().is_some_and(|c| {
                        c.items
                            .iter()
                            .any(|it| matches!(it, ast::ContractItem::Sync(_)))
                    });
                    let is_trust = f.with_contract.as_ref().is_some_and(|c| {
                        c.items
                            .iter()
                            .any(|it| matches!(it, ast::ContractItem::Trust(_)))
                    });
                    method_sync_only.insert(f.name.clone(), is_sync);
                    method_requires_trust.insert(f.name.clone(), is_trust);
                    let mut dummy_diags = Vec::new();
                    method_must_use.insert(
                        f.name.clone(),
                        items::decls::parse_must_use_attr(&member.attributes, &mut dummy_diags),
                    );
                    let mut full_lifetimes = tr_lifetimes.clone();
                    for gp in &f.generics {
                        if matches!(gp.kind, ast::GenericParamKind::Scope) {
                            full_lifetimes.push(gp.name.as_str());
                        }
                    }
                    let mut perms = f
                        .with_contract
                        .as_ref()
                        .map(|c| {
                            extract_scope_perms_from_contract(
                                c,
                                &full_lifetimes,
                                &collected,
                                target_mid,
                                &types,
                            )
                        })
                        .unwrap_or_default();
                    if matches!(f.body, ast::FunctionBody::Declaration) {
                        for ridx in 0..full_lifetimes.len() {
                            let r = ridx as u32;
                            if !perms.iter().any(|p| p.region == r) {
                                perms.push(EffectiveScopePerm::from(
                                    &zil_ir::body::ScopeAccessContract::none(r),
                                ));
                            }
                        }
                        perms.sort();
                        perms.dedup();
                    }
                    method_scope_contracts.insert(f.name.clone(), perms);
                    if let Some(tmd) =
                        tdecl.and_then(|td| td.methods.iter().find(|m| m.name == f.name))
                    {
                        let norm_params: Vec<Ty> = tmd
                            .params
                            .iter()
                            .map(|&pt| collected.normalize_ty(pt, &mut types))
                            .collect();
                        let ptys: Vec<String> = norm_params
                            .iter()
                            .map(|&pt| format_ty_canonical(pt, &collected, &types))
                            .collect();
                        let pdigs: Vec<Fingerprint> = norm_params
                            .iter()
                            .map(|&pt| canonical_ty_digest(pt, &collected, &types))
                            .collect();
                        let pexcl: Vec<bool> = norm_params
                            .iter()
                            .map(|&pt| {
                                matches!(
                                    types.data(types.shallow(pt)),
                                    TyData::Ref { mutable: true, .. }
                                )
                            })
                            .collect();
                        let norm_res = collected.normalize_ty(tmd.result, &mut types);
                        let rty = format_ty_canonical(norm_res, &collected, &types);
                        let rdig = canonical_ty_digest(norm_res, &collected, &types);
                        method_param_types.insert(f.name.clone(), ptys.clone());
                        method_param_type_digests.insert(f.name.clone(), pdigs.clone());
                        method_result_types.insert(f.name.clone(), rty.clone());
                        method_result_type_digests.insert(f.name.clone(), rdig);
                        resolved_decls.insert(
                            (f.span.start, f.span.end),
                            ResolvedDeclSig {
                                canonical_name: format!("{}::{}", tr.name, f.name),
                                param_names: f.params.iter().map(|p| p.name.clone()).collect(),
                                param_types: ptys,
                                param_type_digests: pdigs,
                                param_is_exclusive_ref: pexcl,
                                result_type: rty,
                                result_type_digest: rdig,
                                requires_trust: tmd.requires_trust,
                                is_public_trait_impl: false,
                            },
                        );
                    }
                }
            }
            traits.insert(
                tr.name.clone(),
                EffectiveTraitSig {
                    name: tr.name.clone(),
                    method_sync_only,
                    method_requires_trust,
                    method_scope_contracts,
                    method_must_use,
                    method_param_types,
                    method_param_type_digests,
                    method_result_types,
                    method_result_type_digests,
                },
            );
        }
    }

    // Populate span-keyed compiler-resolved signatures for every function, inherent/generic impl
    // method, trait impl method, trait method, and extern in `target_mid` so the formal interface
    // uses the compiler's resolved types (expanding generic aliases & default receivers) instead
    // of fragile AST source-text matching.
    let mut trait_impl_by_fn: BTreeMap<usize, usize> = BTreeMap::new();
    for (imp_idx, imp) in collected.trait_impls.iter().enumerate() {
        for (_, fref) in &imp.methods {
            trait_impl_by_fn.insert(fref.0 as usize, imp_idx);
        }
    }
    for (fidx, fdecl) in collected.fns.iter().enumerate() {
        if fdecl.module != target_mid {
            continue;
        }
        let norm_param_tys: Vec<Ty> = fdecl
            .params
            .iter()
            .map(|p| collected.normalize_ty(p.ty, &mut types))
            .collect();
        let param_names: Vec<String> = fdecl.params.iter().map(|p| p.name.clone()).collect();
        let param_types: Vec<String> = norm_param_tys
            .iter()
            .map(|&t| format_ty_canonical(t, &collected, &types))
            .collect();
        let param_type_digests: Vec<Fingerprint> = norm_param_tys
            .iter()
            .map(|&t| canonical_ty_digest(t, &collected, &types))
            .collect();
        let param_is_exclusive_ref: Vec<bool> = norm_param_tys
            .iter()
            .map(|&t| {
                matches!(
                    types.data(types.shallow(t)),
                    TyData::Ref { mutable: true, .. }
                )
            })
            .collect();
        let norm_res = collected.normalize_ty(fdecl.result, &mut types);
        let result_type = format_ty_canonical(norm_res, &collected, &types);
        let result_type_digest = canonical_ty_digest(norm_res, &collected, &types);

        let (canonical_name, is_public_trait_impl) =
            if let Some(&imp_idx) = trait_impl_by_fn.get(&fidx) {
                let imp = &collected.trait_impls[imp_idx];
                let target_norm = collected.normalize_ty(imp.target, &mut types);
                let target_str = strip_module_prefix(
                    &format_ty_canonical(target_norm, &collected, &types),
                    &target.path,
                );
                let tr_decl = collected.trait_decl(imp.trait_ref);
                let tr_base = strip_module_prefix(&tr_decl.name, &target.path);
                let tr_full = if imp.trait_args.is_empty() {
                    tr_base
                } else {
                    let args_str: Vec<String> = imp
                        .trait_args
                        .iter()
                        .map(|&a| {
                            let an = collected.normalize_ty(a, &mut types);
                            strip_module_prefix(
                                &format_ty_canonical(an, &collected, &types),
                                &target.path,
                            )
                        })
                        .collect();
                    format!("{tr_base}<{}>", args_str.join(","))
                };
                let method_name = fdecl.name.rsplit("::").next().unwrap_or(&fdecl.name);
                let trait_is_pub = tr_decl.module != target_mid
                    || traits.contains_key(&strip_module_prefix(&tr_decl.name, &target.path));
                let target_is_pub = match types.data(types.shallow(target_norm)) {
                    TyData::Adt { adt, .. } => {
                        let ad = collected.adt(*adt);
                        ad.module != target_mid
                            || adts.contains_key(&strip_module_prefix(&ad.name, &target.path))
                    }
                    TyData::Unit
                    | TyData::Bool
                    | TyData::Never
                    | TyData::Int(_)
                    | TyData::Float(_)
                    | TyData::Tuple(_)
                    | TyData::Union { .. }
                    | TyData::Array { .. }
                    | TyData::Slice(_)
                    | TyData::Ref { .. }
                    | TyData::ScopePtr { .. }
                    | TyData::RawPtr { .. }
                    | TyData::Opaque(_)
                    | TyData::ErrorUnion { .. }
                    | TyData::FnPtr { .. }
                    | TyData::Closure { .. }
                    | TyData::ImplCallable { .. }
                    | TyData::OpaqueReturn { .. }
                    | TyData::Dyn { .. }
                    | TyData::DynCallable { .. }
                    | TyData::BoxDyn { .. }
                    | TyData::Param(_)
                    | TyData::SelfParam
                    | TyData::Assoc { .. }
                    | TyData::ArrayConst { .. }
                    | TyData::ConstParam(_)
                    | TyData::ConstU32(_)
                    | TyData::Type
                    | TyData::Var(_)
                    | TyData::Error => true,
                };
                (
                    format!("<{target_str} as {tr_full}>::{method_name}"),
                    trait_is_pub && target_is_pub,
                )
            } else if let Some(self_ty) = fdecl.self_ty {
                let self_norm = collected.normalize_ty(self_ty, &mut types);
                let method_name = fdecl.name.rsplit("::").next().unwrap_or(&fdecl.name);
                let host_ty = strip_module_prefix(
                    &format_ty_canonical(self_norm, &collected, &types),
                    &target.path,
                );
                (format!("{host_ty}::{method_name}"), false)
            } else {
                (strip_module_prefix(&fdecl.name, &target.path), false)
            };

        resolved_decls.insert(
            (fdecl.ast.span.start, fdecl.ast.span.end),
            ResolvedDeclSig {
                canonical_name,
                param_names,
                param_types,
                param_type_digests,
                param_is_exclusive_ref,
                result_type,
                result_type_digest,
                requires_trust: fdecl.requires_trust,
                is_public_trait_impl,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_resolved_traits_and_externs(
        items: &[ast::Item],
        target_mid: ModIdx,
        target_path: &str,
        collected: &Items<'_>,
        types: &mut Types,
        resolved_decls: &mut BTreeMap<(usize, usize), ResolvedDeclSig>,
    ) {
        for item in items {
            match &item.kind {
                ast::ItemKind::Trait(tr) => {
                    if let Some(tdecl) = collected.traits.iter().find(|t| {
                        t.module == target_mid
                            && (t.span == item.span
                                || strip_module_prefix(&t.name, target_path) == tr.name)
                    }) {
                        for member in &tr.members {
                            if let ast::ItemKind::Function(f) = &member.kind
                                && !resolved_decls.contains_key(&(f.span.start, f.span.end))
                                && let Some(tmd) = tdecl.methods.iter().find(|m| m.name == f.name)
                            {
                                let norm_params: Vec<Ty> = tmd
                                    .params
                                    .iter()
                                    .map(|&pt| collected.normalize_ty(pt, types))
                                    .collect();
                                let ptys: Vec<String> = norm_params
                                    .iter()
                                    .map(|&pt| format_ty_canonical(pt, collected, types))
                                    .collect();
                                let pdigs: Vec<Fingerprint> = norm_params
                                    .iter()
                                    .map(|&pt| canonical_ty_digest(pt, collected, types))
                                    .collect();
                                let pexcl: Vec<bool> = norm_params
                                    .iter()
                                    .map(|&pt| {
                                        matches!(
                                            types.data(types.shallow(pt)),
                                            TyData::Ref { mutable: true, .. }
                                        )
                                    })
                                    .collect();
                                let norm_res = collected.normalize_ty(tmd.result, types);
                                let rty = format_ty_canonical(norm_res, collected, types);
                                let rdig = canonical_ty_digest(norm_res, collected, types);
                                resolved_decls.insert(
                                    (f.span.start, f.span.end),
                                    ResolvedDeclSig {
                                        canonical_name: format!("{}::{}", tr.name, f.name),
                                        param_names: f
                                            .params
                                            .iter()
                                            .map(|p| p.name.clone())
                                            .collect(),
                                        param_types: ptys,
                                        param_type_digests: pdigs,
                                        param_is_exclusive_ref: pexcl,
                                        result_type: rty,
                                        result_type_digest: rdig,
                                        requires_trust: tmd.requires_trust,
                                        is_public_trait_impl: false,
                                    },
                                );
                            }
                        }
                    }
                }
                ast::ItemKind::Extern { function, .. } => {
                    if let Some(fd) = collected.foreigns.iter().find(|fd| {
                        fd.span == item.span
                            || fd.span == function.span
                            || strip_module_prefix(&fd.name, target_path) == function.name
                    }) {
                        let norm_params: Vec<Ty> = fd
                            .params
                            .iter()
                            .map(|&pt| collected.normalize_ty(pt, types))
                            .collect();
                        let ptys: Vec<String> = norm_params
                            .iter()
                            .map(|&pt| format_ty_canonical(pt, collected, types))
                            .collect();
                        let pdigs: Vec<Fingerprint> = norm_params
                            .iter()
                            .map(|&pt| canonical_ty_digest(pt, collected, types))
                            .collect();
                        let pexcl: Vec<bool> = norm_params
                            .iter()
                            .map(|&pt| {
                                matches!(
                                    types.data(types.shallow(pt)),
                                    TyData::Ref { mutable: true, .. }
                                )
                            })
                            .collect();
                        let norm_res = collected.normalize_ty(fd.result, types);
                        let rty = format_ty_canonical(norm_res, collected, types);
                        let rdig = canonical_ty_digest(norm_res, collected, types);
                        resolved_decls.insert(
                            (function.span.start, function.span.end),
                            ResolvedDeclSig {
                                canonical_name: function.name.clone(),
                                param_names: function
                                    .params
                                    .iter()
                                    .map(|p| p.name.clone())
                                    .collect(),
                                param_types: ptys,
                                param_type_digests: pdigs,
                                param_is_exclusive_ref: pexcl,
                                result_type: rty,
                                result_type_digest: rdig,
                                requires_trust: fd.requires_trust || !fd.trusted,
                                is_public_trait_impl: false,
                            },
                        );
                    }
                }
                ast::ItemKind::Meta(ast::MetaItem::If {
                    then_items,
                    else_items,
                    ..
                }) => {
                    collect_resolved_traits_and_externs(
                        then_items,
                        target_mid,
                        target_path,
                        collected,
                        types,
                        resolved_decls,
                    );
                    collect_resolved_traits_and_externs(
                        else_items,
                        target_mid,
                        target_path,
                        collected,
                        types,
                        resolved_decls,
                    );
                }
                ast::ItemKind::Meta(ast::MetaItem::For { items: sub, .. }) => {
                    collect_resolved_traits_and_externs(
                        sub,
                        target_mid,
                        target_path,
                        collected,
                        types,
                        resolved_decls,
                    );
                }
                ast::ItemKind::Import(_)
                | ast::ItemKind::Function(_)
                | ast::ItemKind::Aggregate(_)
                | ast::ItemKind::Enum(_)
                | ast::ItemKind::Impl(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Meta(
                    ast::MetaItem::Spec { .. }
                    | ast::MetaItem::Proof { .. }
                    | ast::MetaItem::Formal(_)
                    | ast::MetaItem::Emit(_),
                ) => {}
            }
        }
    }
    collect_resolved_traits_and_externs(
        &target.ast.items,
        target_mid,
        &target.path,
        &collected,
        &mut types,
        &mut resolved_decls,
    );

    Ok(EffectiveModuleSignature {
        module_path: target.path.clone(),
        adts,
        functions,
        traits,
        resolved_decls,
    })
}

/// Checks whether upgrading `old` to `new` preserves cross-package compatibility
/// (`zil_scope.md §7.3, §12 L520–L521, L528–L529, L531`).
pub fn check_effective_sig_compat(
    old: &EffectiveModuleSignature,
    new: &EffectiveModuleSignature,
) -> Vec<EffectiveSigBreak> {
    let mut breaks = Vec::new();

    for (name, old_adt) in &old.adts {
        let Some(new_adt) = new.adts.get(name) else {
            breaks.push(EffectiveSigBreak::RemovedItem { item: name.clone() });
            continue;
        };
        if old_adt.is_send && !new_adt.is_send {
            breaks.push(EffectiveSigBreak::LostCapability {
                item: name.clone(),
                capability: "Send",
            });
        }
        if old_adt.is_share && !new_adt.is_share {
            breaks.push(EffectiveSigBreak::LostCapability {
                item: name.clone(),
                capability: "Share",
            });
        }
        if old_adt.is_copy && !new_adt.is_copy {
            breaks.push(EffectiveSigBreak::LostCapability {
                item: name.clone(),
                capability: "Copy",
            });
        }
        if old_adt.is_stable_addr && !new_adt.is_stable_addr {
            breaks.push(EffectiveSigBreak::LostCapability {
                item: name.clone(),
                capability: "StableAddr",
            });
        }
        if !old_adt.is_linear && new_adt.is_linear {
            breaks.push(EffectiveSigBreak::GainedObligation {
                item: name.clone(),
                obligation: "Linear",
            });
        }
        if !old_adt.needs_drop && new_adt.needs_drop {
            breaks.push(EffectiveSigBreak::GainedObligation {
                item: name.clone(),
                obligation: "Drop",
            });
        }
        if old_adt.must_use.is_none() && new_adt.must_use.is_some() {
            breaks.push(EffectiveSigBreak::GainedObligation {
                item: name.clone(),
                obligation: "#[must_use]",
            });
        }
        if old_adt.scope_addr != new_adt.scope_addr {
            breaks.push(EffectiveSigBreak::SignatureMismatch {
                item: name.clone(),
                detail: format!(
                    "scope addressing changed from {:?} to {:?}",
                    old_adt.scope_addr, new_adt.scope_addr
                ),
            });
        }
        // Check public fields borrowed by private fields & borrow mode (`§12 L528–L529`).
        let mut all_borrowed: BTreeSet<&String> = BTreeSet::new();
        all_borrowed.extend(old_adt.private_borrows_of_public.keys());
        all_borrowed.extend(new_adt.private_borrows_of_public.keys());
        for field in all_borrowed {
            let old_m = old_adt.private_borrows_of_public.get(field).copied();
            let new_m = new_adt.private_borrows_of_public.get(field).copied();
            // Adding a new borrow of a public field, or upgrading `^` to `~`, is breaking.
            let breaking = match (old_m, new_m) {
                (None, Some(_)) => true,
                (Some(false), Some(true)) => true,
                (Some(_), None) | (Some(true), Some(false)) => false,
                (a, b) => a != b,
            };
            if breaking {
                breaks.push(EffectiveSigBreak::ChangedPrivateBorrowOfPublic {
                    adt: name.clone(),
                    field: field.clone(),
                    old_exclusive: old_m,
                    new_exclusive: new_m,
                });
            }
        }
        // Check variance weakening (e.g. Covariant -> Invariant).
        for (pi, (&ov, &nv)) in old_adt
            .type_variances
            .iter()
            .zip(new_adt.type_variances.iter())
            .enumerate()
        {
            if !variance_compat(ov, nv) {
                breaks.push(EffectiveSigBreak::ChangedVariance {
                    adt: name.clone(),
                    param_index: pi,
                });
            }
        }
        // Check public fields compatibility using structural type-tree digests.
        for ((pf, pty), pdig) in old_adt
            .public_fields
            .iter()
            .zip(old_adt.public_field_type_digests.iter())
        {
            if !new_adt
                .public_fields
                .iter()
                .zip(new_adt.public_field_type_digests.iter())
                .any(|((nf, _), ndig)| nf == pf && ndig == pdig)
            {
                breaks.push(EffectiveSigBreak::SignatureMismatch {
                    item: format!("{name}.{pf}"),
                    detail: format!("public field `{pf}: {pty}` removed or changed"),
                });
            }
        }
        // Check declaration-level generic bounds (`spec/traits.md §4`):
        // tightening breaks constructors and weakening breaks downstream implied-bound consumers.
        if old_adt.generic_bounds != new_adt.generic_bounds {
            breaks.push(EffectiveSigBreak::SignatureMismatch {
                item: name.clone(),
                detail:
                    "ADT generic parameter bounds changed (affects constructors and implied bounds)"
                        .to_string(),
            });
        }
    }

    for (name, old_fn) in &old.functions {
        let Some(new_fn) = new.functions.get(name) else {
            breaks.push(EffectiveSigBreak::RemovedItem { item: name.clone() });
            continue;
        };
        if old_fn.type_params != new_fn.type_params
            || old_fn.param_type_digests != new_fn.param_type_digests
            || old_fn.result_type_digest != new_fn.result_type_digest
        {
            breaks.push(EffectiveSigBreak::SignatureMismatch {
                item: name.clone(),
                detail: "parameter or return types changed".to_string(),
            });
        }
        if old_fn.must_use.is_none() && new_fn.must_use.is_some() {
            breaks.push(EffectiveSigBreak::GainedObligation {
                item: name.clone(),
                obligation: "#[must_use]",
            });
        }
        if !old_fn.requires_trust && new_fn.requires_trust {
            breaks.push(EffectiveSigBreak::GainedObligation {
                item: name.clone(),
                obligation: "with trust",
            });
        }
        // Contravariant generic parameter bounds (covers named `<T: ...>` and anonymous `#Trait`):
        // upgrading must NOT require stricter bounds or replace required traits on callers.
        for (pi, (ob, nb)) in old_fn
            .generic_bounds
            .iter()
            .zip(new_fn.generic_bounds.iter())
            .enumerate()
        {
            if (!ob.copy && nb.copy)
                || (!ob.send && nb.send)
                || (!ob.share && nb.share)
                || (ob.maybe_linear && !nb.maybe_linear)
                || ob.const_ty_digest != nb.const_ty_digest
            {
                breaks.push(EffectiveSigBreak::SignatureMismatch {
                    item: name.clone(),
                    detail: format!("generic parameter T{pi} tightened capability or const bound"),
                });
            }
            for (ti, tdig) in nb.trait_digests.iter().enumerate() {
                if !ob.trait_digests.contains(tdig) {
                    let tr_disp = nb.traits.get(ti).map(String::as_str).unwrap_or("<trait>");
                    breaks.push(EffectiveSigBreak::SignatureMismatch {
                        item: name.clone(),
                        detail: format!(
                            "generic parameter T{pi} added or changed trait bound `{tr_disp}`"
                        ),
                    });
                }
            }
            match (&ob.callable, &nb.callable) {
                (None, None) => {}
                (Some(_), None) => {}
                (None, Some(_)) => {
                    breaks.push(EffectiveSigBreak::SignatureMismatch {
                        item: name.clone(),
                        detail: format!("generic parameter T{pi} added callable bound"),
                    });
                }
                (Some(oc), Some(nc)) => {
                    if oc.param_type_digests != nc.param_type_digests
                        || oc.result_type_digest != nc.result_type_digest
                        || nc.kind > oc.kind
                    {
                        breaks.push(EffectiveSigBreak::SignatureMismatch {
                            item: name.clone(),
                            detail: format!(
                                "generic parameter T{pi} changed or tightened callable bound"
                            ),
                        });
                    }
                }
            }
        }
        // Covariant opaque return bounds (`-> #Trait` / `-> #Fn...`):
        // upgrading must NOT drop promised capabilities or weaken returned callable kind.
        match (&old_fn.opaque_return_bounds, &new_fn.opaque_return_bounds) {
            (None, None) => {}
            (Some(ob), Some(nb)) => {
                if (ob.copy && !nb.copy)
                    || (ob.send && !nb.send)
                    || (ob.share && !nb.share)
                    || (!ob.maybe_linear && nb.maybe_linear)
                {
                    breaks.push(EffectiveSigBreak::SignatureMismatch {
                        item: name.clone(),
                        detail: "opaque return type dropped capability bound".to_string(),
                    });
                }
                for (ti, tdig) in ob.trait_digests.iter().enumerate() {
                    if !nb.trait_digests.contains(tdig) {
                        let tr_disp = ob.traits.get(ti).map(String::as_str).unwrap_or("<trait>");
                        breaks.push(EffectiveSigBreak::SignatureMismatch {
                            item: name.clone(),
                            detail: format!("opaque return type dropped trait bound `{tr_disp}`"),
                        });
                    }
                }
                match (&ob.callable, &nb.callable) {
                    (None, None) => {}
                    (Some(oc), Some(nc)) => {
                        if oc.param_type_digests != nc.param_type_digests
                            || oc.result_type_digest != nc.result_type_digest
                            || nc.kind < oc.kind
                        {
                            breaks.push(EffectiveSigBreak::SignatureMismatch {
                                item: name.clone(),
                                detail: "opaque return callable signature changed or weakened"
                                    .to_string(),
                            });
                        }
                    }
                    _ => {
                        breaks.push(EffectiveSigBreak::SignatureMismatch {
                            item: name.clone(),
                            detail: "opaque return callable shape changed".to_string(),
                        });
                    }
                }
            }
            _ => {
                breaks.push(EffectiveSigBreak::SignatureMismatch {
                    item: name.clone(),
                    detail: "opaque return contract changed".to_string(),
                });
            }
        }
        if !old_fn.may_suspend && new_fn.may_suspend {
            breaks.push(EffectiveSigBreak::GainedMaySuspend { item: name.clone() });
        }
        if !old_fn.may_suspend {
            for cond in &new_fn.suspend_conditions {
                if !old_fn.suspend_conditions.contains(cond) {
                    breaks.push(EffectiveSigBreak::GainedSuspendCondition {
                        item: name.clone(),
                        condition: cond.clone(),
                    });
                }
            }
        }
        // Conditional and explicit domain-borrow dependencies (`spec/semantic-kernel.md §10.6`):
        // adding a new across-suspend or return domain-borrow dependency breaks `serial @w` callers.
        for dep in &new_fn.domain_borrow_deps {
            if !old_fn.domain_borrow_deps.contains(dep) {
                breaks.push(EffectiveSigBreak::GainedDomainBorrowDep {
                    item: name.clone(),
                    dep: dep.clone(),
                });
            }
        }
        // Receiver contract compatibility: new must not demand more permissions than old.
        match (&old_fn.receiver_contract, &new_fn.receiver_contract) {
            (EffectiveReceiverContract::Whole, _) => {}
            (EffectiveReceiverContract::None, EffectiveReceiverContract::None) => {}
            (EffectiveReceiverContract::Bounded(_), EffectiveReceiverContract::Whole) => {
                breaks.push(EffectiveSigBreak::ExpandedContract {
                    item: name.clone(),
                    detail: "bounded `with self{...}` widened to whole receiver".to_string(),
                });
            }
            (
                EffectiveReceiverContract::Bounded(old_map),
                EffectiveReceiverContract::Bounded(new_map),
            ) => {
                for (field, &new_write) in new_map {
                    match old_map.get(field).copied() {
                        None => breaks.push(EffectiveSigBreak::ExpandedContract {
                            item: name.clone(),
                            detail: format!("receiver contract added access to `{field}`"),
                        }),
                        Some(false) if new_write => {
                            breaks.push(EffectiveSigBreak::ExpandedContract {
                                item: name.clone(),
                                detail: format!(
                                    "receiver contract upgraded `{field}` from `^` to `~`"
                                ),
                            })
                        }
                        Some(_) => {}
                    }
                }
            }
            _ => {
                breaks.push(EffectiveSigBreak::ExpandedContract {
                    item: name.clone(),
                    detail: "receiver contract shape changed".to_string(),
                });
            }
        }
        // Scope contract compatibility: new must not demand more scope permissions than old.
        let scope_perm_covers = |allowed: &EffectiveScopePerm, demanded: &EffectiveScopePerm| {
            allowed.region == demanded.region
                && (!demanded.read_all || allowed.read_all)
                && (!demanded.write_all || allowed.write_all)
                && (!demanded.place || allowed.place)
                && (allowed.write_all
                    || demanded
                        .write_fields
                        .iter()
                        .all(|f| allowed.write_fields.contains(f)))
                && (allowed.read_all
                    || demanded.read_fields.iter().all(|f| {
                        allowed.read_fields.contains(f) || allowed.write_fields.contains(f)
                    }))
        };
        for nsp in &new_fn.scope_contracts {
            let covered = old_fn
                .scope_contracts
                .iter()
                .any(|osp| scope_perm_covers(osp, nsp));
            if !covered && !old_fn.scope_contracts.is_empty() {
                breaks.push(EffectiveSigBreak::ExpandedContract {
                    item: name.clone(),
                    detail: format!(
                        "scope contract for region {} expanded (read_all={}, write_all={}, place={})",
                        nsp.region, nsp.read_all, nsp.write_all, nsp.place
                    ),
                });
            }
        }
        // Callback upper-bound compatibility (contravariant: new must NOT narrow the
        // permissions accepted by a callback parameter, `§7.3, §12 L531`).
        for old_cb in &old_fn.callback_bounds {
            let Some(new_cb) = new_fn
                .callback_bounds
                .iter()
                .find(|c| c.param_index == old_cb.param_index)
            else {
                continue;
            };
            if !old_cb.sync_only && new_cb.sync_only {
                breaks.push(EffectiveSigBreak::NarrowedCallbackUpperBound {
                    item: name.clone(),
                    param_index: old_cb.param_index,
                    detail: "callback parameter narrowed to `with sync`".to_string(),
                });
            }
            for osp in &old_cb.scope_perms {
                let still_allowed = new_cb
                    .scope_perms
                    .iter()
                    .any(|nsp| scope_perm_covers(nsp, osp));
                if !still_allowed {
                    breaks.push(EffectiveSigBreak::NarrowedCallbackUpperBound {
                        item: name.clone(),
                        param_index: old_cb.param_index,
                        detail: format!(
                            "callback upper bound narrowed for region {} (old read_all={}, write_all={}, place={})",
                            osp.region, osp.read_all, osp.write_all, osp.place
                        ),
                    });
                }
            }
        }
    }

    for (tname, old_tr) in &old.traits {
        let Some(new_tr) = new.traits.get(tname) else {
            breaks.push(EffectiveSigBreak::RemovedItem {
                item: tname.clone(),
            });
            continue;
        };
        for (mname, &old_sync) in &old_tr.method_sync_only {
            let item = format!("{tname}.{mname}");
            let Some(&new_sync) = new_tr.method_sync_only.get(mname) else {
                breaks.push(EffectiveSigBreak::RemovedItem { item });
                continue;
            };
            if old_sync && !new_sync {
                breaks.push(EffectiveSigBreak::GainedMaySuspend { item: item.clone() });
            } else if !old_sync && new_sync {
                breaks.push(EffectiveSigBreak::ExpandedContract {
                    item: item.clone(),
                    detail: "trait method narrowed to `with sync` (breaks suspending impls)"
                        .to_string(),
                });
            }
            let old_perms = old_tr
                .method_scope_contracts
                .get(mname)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let new_perms = new_tr
                .method_scope_contracts
                .get(mname)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if old_perms != new_perms {
                breaks.push(EffectiveSigBreak::ExpandedContract {
                    item: item.clone(),
                    detail: "trait method scope contract changed (breaks callers or impls)"
                        .to_string(),
                });
            }
            let old_trust = old_tr
                .method_requires_trust
                .get(mname)
                .copied()
                .unwrap_or(false);
            let new_trust = new_tr
                .method_requires_trust
                .get(mname)
                .copied()
                .unwrap_or(false);
            if !old_trust && new_trust {
                breaks.push(EffectiveSigBreak::GainedObligation {
                    item: item.clone(),
                    obligation: "with trust",
                });
            }
            let old_mu = old_tr.method_must_use.get(mname).and_then(|o| o.as_ref());
            let new_mu = new_tr.method_must_use.get(mname).and_then(|o| o.as_ref());
            if old_mu.is_none() && new_mu.is_some() {
                breaks.push(EffectiveSigBreak::GainedObligation {
                    item: item.clone(),
                    obligation: "#[must_use]",
                });
            }
            if old_tr.method_param_type_digests.get(mname)
                != new_tr.method_param_type_digests.get(mname)
                || old_tr.method_result_type_digests.get(mname)
                    != new_tr.method_result_type_digests.get(mname)
            {
                breaks.push(EffectiveSigBreak::SignatureMismatch {
                    item,
                    detail: "trait method parameter or return types changed".to_string(),
                });
            }
        }
    }

    breaks
}

fn variance_compat(old: Variance, new: Variance) -> bool {
    match (old, new) {
        (a, b) if a == b => true,
        (_, Variance::Bivariant) => true,
        (Variance::Invariant, _) => true,
        _ => false,
    }
}

fn collect_source_ref_names(
    src: &ast::SourceRef,
    pub_fields: &BTreeSet<&str>,
    unique: bool,
    out: &mut BTreeMap<String, bool>,
) {
    match src {
        ast::SourceRef::Path(parts) => {
            if let Some(first) = parts.first()
                && pub_fields.contains(first.as_str())
            {
                let e = out.entry(first.clone()).or_insert(false);
                if unique {
                    *e = true;
                }
            }
        }
        ast::SourceRef::Set(items) => {
            for item in items {
                collect_source_ref_names(item, pub_fields, unique, out);
            }
        }
    }
}

fn collect_sibling_borrows_in_type(
    ty: &ast::TypeRef,
    pub_fields: &BTreeSet<&str>,
    out: &mut BTreeMap<String, bool>,
) {
    match &ty.kind {
        ast::TypeKind::Ref {
            ty: pointee,
            unique,
            source,
        } => {
            if let Some(src) = source {
                collect_source_ref_names(src, pub_fields, *unique, out);
            }
            collect_sibling_borrows_in_type(pointee, pub_fields, out);
        }
        ast::TypeKind::Named { args, .. } => {
            for arg in args {
                if let ast::GenericArg::Type(t) = arg {
                    collect_sibling_borrows_in_type(t, pub_fields, out);
                }
            }
        }
        ast::TypeKind::Tuple(elems) | ast::TypeKind::Union(elems) => {
            for e in elems {
                collect_sibling_borrows_in_type(e, pub_fields, out);
            }
        }
        ast::TypeKind::Array { element, .. }
        | ast::TypeKind::Optional { ty: element }
        | ast::TypeKind::ScopePtr { ty: element, .. }
        | ast::TypeKind::RawPtr { ty: element, .. }
        | ast::TypeKind::Group(element)
        | ast::TypeKind::Relaxed(element) => {
            collect_sibling_borrows_in_type(element, pub_fields, out);
        }
        ast::TypeKind::ErrorUnion { ok, err } => {
            collect_sibling_borrows_in_type(ok, pub_fields, out);
            collect_sibling_borrows_in_type(err, pub_fields, out);
        }
        ast::TypeKind::Function { params, result, .. }
        | ast::TypeKind::ForeignFunction { params, result, .. }
        | ast::TypeKind::Callable { params, result, .. } => {
            for p in params {
                collect_sibling_borrows_in_type(p, pub_fields, out);
            }
            collect_sibling_borrows_in_type(result, pub_fields, out);
        }
        ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => {}
    }
}

fn extract_receiver_contract(
    ast_fn: &ast::Function,
    fdecl: &items::FnDecl<'_>,
    types: &Types,
) -> EffectiveReceiverContract {
    let has_recv = fdecl.self_ty.is_some()
        && fdecl
            .params
            .first()
            .is_some_and(|p| matches!(types.data(p.ty), TyData::Ref { .. }));
    if !has_recv {
        return EffectiveReceiverContract::None;
    }
    let Some(contract) = &ast_fn.with_contract else {
        return EffectiveReceiverContract::Whole;
    };
    let mut saw_self = false;
    let mut map: BTreeMap<String, bool> = BTreeMap::new();
    for item in &contract.items {
        if let ast::ContractItem::Access(access) = item
            && matches!(access.scope, ast::AccessTarget::SelfReceiver)
        {
            saw_self = true;
            match &access.mode {
                ast::AccessMode::Write => return EffectiveReceiverContract::Whole,
                ast::AccessMode::Read => {
                    map.insert("*".to_string(), false);
                }
                ast::AccessMode::Fields(fas) => {
                    for fa in fas {
                        if let ast::FieldAccess::Field {
                            path,
                            wildcard,
                            unique,
                            ..
                        } = fa
                        {
                            let key = if *wildcard {
                                "_".to_string()
                            } else {
                                path.join(".")
                            };
                            let e = map.entry(key).or_insert(false);
                            if *unique {
                                *e = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if saw_self {
        EffectiveReceiverContract::Bounded(map)
    } else {
        EffectiveReceiverContract::Whole
    }
}

fn extract_scope_perm_from_mode(
    region: u32,
    mode: &ast::AccessMode,
    items: &items::Items<'_>,
    mid: ModIdx,
    types: &Types,
) -> EffectiveScopePerm {
    let sc = items::decls::lower_scope_access_contract(region, mode, &|prefix| {
        items.resolve_adt_name_in(mid, prefix, types)
    });
    EffectiveScopePerm::from(&sc)
}

fn extract_scope_perms_from_contract(
    contract: &ast::Contract,
    lifetimes: &[&str],
    items: &items::Items<'_>,
    mid: ModIdx,
    types: &Types,
) -> Vec<EffectiveScopePerm> {
    let mut perms = Vec::new();
    for item in &contract.items {
        if let ast::ContractItem::Access(access) = item
            && let ast::AccessTarget::Scope(sr) = &access.scope
            && let Some(sname) = sr.as_single_name()
            && let Some(ridx) = lifetimes.iter().rposition(|&r| r == sname)
        {
            perms.push(extract_scope_perm_from_mode(
                ridx as u32,
                &access.mode,
                items,
                mid,
                types,
            ));
        }
    }
    perms.sort();
    perms.dedup();
    perms
}

fn extract_callback_bounds(
    ast_fn: &ast::Function,
    region_params: &[String],
    items: &items::Items<'_>,
    mid: ModIdx,
    types: &Types,
) -> Vec<EffectiveCallbackBound> {
    let mut out = Vec::new();
    for (idx, p) in ast_fn.params.iter().enumerate() {
        if let Some(contract) = find_fn_type_with_contract(&p.ty) {
            let mut scope_perms = Vec::new();
            let mut sync_only = false;
            let mut requires_trust = false;
            for item in &contract.items {
                match item {
                    ast::ContractItem::Sync(_) => sync_only = true,
                    ast::ContractItem::Trust(_) => requires_trust = true,
                    ast::ContractItem::Access(access) => {
                        if let ast::AccessTarget::Scope(sr) = &access.scope {
                            let ridx = sr
                                .as_single_name()
                                .and_then(|n| region_params.iter().rposition(|r| r == n))
                                .unwrap_or(0) as u32;
                            scope_perms.push(extract_scope_perm_from_mode(
                                ridx,
                                &access.mode,
                                items,
                                mid,
                                types,
                            ));
                        }
                    }
                }
            }
            scope_perms.sort();
            scope_perms.dedup();
            out.push(EffectiveCallbackBound {
                param_index: idx,
                scope_perms,
                sync_only,
                requires_trust,
            });
        }
    }
    out
}

fn extract_suspend_conditions(
    ast_fn: &ast::Function,
    fdecl: &items::FnDecl<'_>,
    items: &Items<'_>,
    types: &Types,
    susp: &crate::suspend_summary::ModuleSuspendSummary,
) -> Vec<EffectiveSuspendCondition> {
    let mut callable_params: BTreeSet<usize> = BTreeSet::new();
    let mut trait_param_map: BTreeMap<usize, usize> = BTreeMap::new();
    for (pidx, p) in fdecl.params.iter().enumerate() {
        let mut t = types.shallow(p.ty);
        while let TyData::Ref { pointee, .. } = *types.data(t) {
            t = types.shallow(pointee);
        }
        if let TyData::Param(tp) = *types.data(t)
            && let Some(g) = fdecl.generics.get(tp as usize)
        {
            if g.callable.is_some() {
                callable_params.insert(pidx);
            }
            if !g.traits.is_empty() {
                trait_param_map.insert(pidx, tp as usize);
            }
        }
    }
    if callable_params.is_empty() && trait_param_map.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for &pidx in susp.invoked_params(ast_fn) {
        if callable_params.contains(&pidx) {
            out.push(EffectiveSuspendCondition::CallableParam { param_index: pidx });
        }
    }
    for (pidx, method) in susp.invoked_param_methods(ast_fn) {
        let Some(&tp) = trait_param_map.get(pidx) else {
            continue;
        };
        let Some(g) = fdecl.generics.get(tp) else {
            continue;
        };
        let mut emitted = false;
        for bound in &g.traits {
            let tr = items.trait_decl(bound.trait_ref);
            if let Some(m) = tr.methods.iter().find(|m| m.name == *method)
                && !m.sync_only
            {
                out.push(EffectiveSuspendCondition::TraitMethod {
                    type_param: tp,
                    trait_name: tr.name.clone(),
                    method: method.clone(),
                });
                emitted = true;
            }
        }
        // Owned `for x in it` conditionally invokes `std.iter.Close::close(self)`
        // whenever the concrete monomorphized `I: Iterator` implements `Close`
        // (`spec/async.md §8`), even when `I` does not list an explicit `I: Close` bound.
        if !emitted
            && method == "close"
            && g.traits.iter().any(|b| {
                let name = items.trait_decl(b.trait_ref).name.as_str();
                matches!(
                    name,
                    "std.iter.Iterator"
                        | "Iterator"
                        | "std.iter.LendingIterator"
                        | "LendingIterator"
                )
            })
        {
            out.push(EffectiveSuspendCondition::TraitMethod {
                type_param: tp,
                trait_name: "std.iter.Close".to_string(),
                method: "close".to_string(),
            });
        }
    }
    out.sort();
    out.dedup();
    out
}

fn find_fn_type_with_contract(ty: &ast::TypeRef) -> Option<&ast::Contract> {
    match &ty.kind {
        ast::TypeKind::Function { contract, .. } => contract.as_ref(),
        ast::TypeKind::Ref { ty: pointee, .. }
        | ast::TypeKind::Group(pointee)
        | ast::TypeKind::Optional { ty: pointee } => find_fn_type_with_contract(pointee),
        ast::TypeKind::Named { args, .. } => args.iter().find_map(|a| {
            if let ast::GenericArg::Type(t) = a {
                find_fn_type_with_contract(t)
            } else {
                None
            }
        }),
        ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ScopePtr { .. }
        | ast::TypeKind::RawPtr { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Array { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::Relaxed(_)
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

fn strip_module_prefix(full: &str, mod_path: &str) -> String {
    if mod_path.is_empty() {
        return full.to_string();
    }
    let dot_prefix = format!("{mod_path}.");
    if let Some(rest) = full.strip_prefix(&dot_prefix) {
        return rest.to_string();
    }
    let colon_prefix = format!("{mod_path}::");
    full.strip_prefix(&colon_prefix).unwrap_or(full).to_string()
}

fn accumulate_variances(
    ty: Ty,
    pos: Variance,
    types: &Types,
    ty_vars: &mut [Variance],
    reg_vars: &mut [Variance],
) {
    match types.data(ty) {
        TyData::Param(i) => {
            if let Some(slot) = ty_vars.get_mut(*i as usize) {
                *slot = slot.combine(pos);
            }
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            if let Some(r) = region
                && let Some(slot) = reg_vars.get_mut(*r as usize)
            {
                *slot = slot.combine(pos);
            }
            let inner_pos = if *mutable { Variance::Invariant } else { pos };
            accumulate_variances(*pointee, inner_pos, types, ty_vars, reg_vars);
        }
        TyData::ScopePtr { scope, pointee, .. } => {
            if let Some(r) = scope
                && let Some(slot) = reg_vars.get_mut(*r as usize)
            {
                *slot = slot.combine(Variance::Invariant);
            }
            accumulate_variances(*pointee, Variance::Invariant, types, ty_vars, reg_vars);
        }
        TyData::RawPtr { write, pointee } => {
            let inner_pos = if *write { Variance::Invariant } else { pos };
            accumulate_variances(*pointee, inner_pos, types, ty_vars, reg_vars);
        }
        TyData::Opaque(
            OpaqueKind::Cell(inner) | OpaqueKind::Mutex(inner) | OpaqueKind::MutexGuard(inner),
        ) => {
            accumulate_variances(*inner, Variance::Invariant, types, ty_vars, reg_vars);
        }
        TyData::Opaque(
            OpaqueKind::Pool(inner)
            | OpaqueKind::Vec(inner)
            | OpaqueKind::VecIntoIter(inner)
            | OpaqueKind::AsyncTask { result: inner, .. },
        ) => {
            accumulate_variances(*inner, pos, types, ty_vars, reg_vars);
        }
        TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
            for e in elems {
                accumulate_variances(*e, pos, types, ty_vars, reg_vars);
            }
        }
        TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element) => {
            accumulate_variances(*element, pos, types, ty_vars, reg_vars);
        }
        TyData::ErrorUnion { ok, err } => {
            accumulate_variances(*ok, pos, types, ty_vars, reg_vars);
            accumulate_variances(*err, pos, types, ty_vars, reg_vars);
        }
        TyData::Adt { args, regions, .. } => {
            for a in args {
                accumulate_variances(*a, pos, types, ty_vars, reg_vars);
            }
            for r in regions {
                if let Some(ri) = r
                    && let Some(slot) = reg_vars.get_mut(*ri as usize)
                {
                    *slot = slot.combine(pos);
                }
            }
        }
        TyData::FnPtr { params, result, .. } => {
            for p in params {
                accumulate_variances(*p, pos.invert(), types, ty_vars, reg_vars);
            }
            accumulate_variances(*result, pos, types, ty_vars, reg_vars);
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Opaque(_)
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. }
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => {}
    }
}

fn ty_is_copy_simple(ty: Ty, items: &Items<'_>, types: &Types) -> bool {
    match types.data(ty) {
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::RawPtr { .. }
        | TyData::ScopePtr { .. }
        | TyData::FnPtr { .. } => true,
        TyData::Ref { mutable, .. } => !mutable,
        TyData::Tuple(elems) => elems.iter().all(|e| ty_is_copy_simple(*e, items, types)),
        TyData::Array { element, .. } => ty_is_copy_simple(*element, items, types),
        TyData::Adt { adt, .. } => {
            let d = items.adt(*adt);
            !d.user_drop
                && !d.is_linear
                && d.scope_addr.is_none()
                && d.variants.iter().all(|v| {
                    v.fields
                        .iter()
                        .all(|f| ty_is_copy_simple(f.ty, items, types))
                })
        }
        TyData::Slice(_)
        | TyData::Opaque(_)
        | TyData::ErrorUnion { .. }
        | TyData::Union { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::BoxDyn { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ArrayConst { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

fn ty_is_stable_addr(ty: Ty, items: &Items<'_>, types: &Types) -> bool {
    match types.data(ty) {
        TyData::Opaque(
            OpaqueKind::Pool(_)
            | OpaqueKind::Vec(_)
            | OpaqueKind::VecIntoIter(_)
            | OpaqueKind::ScopeArena(_),
        )
        | TyData::BoxDyn { .. }
        | TyData::ScopePtr { .. } => true,
        TyData::Adt { adt, .. } => items.adt(*adt).scope_addr.is_some(),
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Tuple(_)
        | TyData::Union { .. }
        | TyData::Array { .. }
        | TyData::ArrayConst { .. }
        | TyData::Slice(_)
        | TyData::Ref { .. }
        | TyData::RawPtr { .. }
        | TyData::Opaque(_)
        | TyData::ErrorUnion { .. }
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

fn ty_needs_drop(ty: Ty, items: &Items<'_>, types: &Types, seen: &mut Vec<AdtRef>) -> bool {
    match types.data(ty) {
        TyData::BoxDyn { .. }
        | TyData::Opaque(
            OpaqueKind::Pool(_)
            | OpaqueKind::Vec(_)
            | OpaqueKind::VecIntoIter(_)
            | OpaqueKind::ScopeArena(_)
            | OpaqueKind::Mutex(_)
            | OpaqueKind::MutexGuard(_)
            | OpaqueKind::AsyncTaskScope(_)
            | OpaqueKind::AsyncTask { .. }
            | OpaqueKind::AsyncTaskGroup
            | OpaqueKind::AsyncTaskReservation { .. },
        ) => true,
        TyData::Opaque(OpaqueKind::Cell(inner)) => ty_needs_drop(*inner, items, types, seen),
        TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
            elems.iter().any(|e| ty_needs_drop(*e, items, types, seen))
        }
        TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
            ty_needs_drop(*element, items, types, seen)
        }
        TyData::ErrorUnion { ok, err } => {
            ty_needs_drop(*ok, items, types, seen) || ty_needs_drop(*err, items, types, seen)
        }
        TyData::Adt { adt, args, .. } => {
            if seen.contains(adt) {
                return false;
            }
            seen.push(*adt);
            let d = items.adt(*adt);
            if d.user_drop || d.scope_addr.is_some() {
                return true;
            }
            if args.iter().any(|a| ty_needs_drop(*a, items, types, seen)) {
                return true;
            }
            d.variants.iter().any(|v| {
                v.fields
                    .iter()
                    .any(|f| ty_needs_drop(f.ty, items, types, seen))
            })
        }
        TyData::Unit
        | TyData::Bool
        | TyData::Never
        | TyData::Int(_)
        | TyData::Float(_)
        | TyData::Slice(_)
        | TyData::Ref { .. }
        | TyData::ScopePtr { .. }
        | TyData::RawPtr { .. }
        | TyData::Opaque(_)
        | TyData::FnPtr { .. }
        | TyData::Closure { .. }
        | TyData::ImplCallable { .. }
        | TyData::OpaqueReturn { .. }
        | TyData::Dyn { .. }
        | TyData::DynCallable { .. }
        | TyData::Param(_)
        | TyData::SelfParam
        | TyData::Assoc { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error => false,
    }
}

fn needs_postfix_parens(ty: Ty, types: &Types) -> bool {
    matches!(
        types.data(types.shallow(ty)),
        TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
    )
}

fn format_ty_postfix_base(ty: Ty, items: &Items<'_>, types: &Types) -> String {
    let s = format_ty_canonical(ty, items, types);
    if needs_postfix_parens(ty, types) {
        format!("({s})")
    } else {
        s
    }
}

fn format_ty_error_operand(ty: Ty, items: &Items<'_>, types: &Types) -> String {
    let s = format_ty_canonical(ty, items, types);
    if matches!(
        types.data(types.shallow(ty)),
        TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
    ) {
        format!("({s})")
    } else {
        s
    }
}

fn qualified_adt_name(adt: AdtRef, items: &Items<'_>) -> String {
    let decl = items.adt(adt);
    if adt.0 <= 4 {
        return decl.name.clone();
    }
    let mod_path = &items.modules[decl.module.0 as usize].path;
    if mod_path.is_empty() || decl.name.contains('.') {
        decl.name.clone()
    } else {
        format!("{mod_path}.{}", decl.name)
    }
}

fn encode_opt_u32(val: Option<u32>, h: &mut FingerprintBuilder) {
    match val {
        None => h.update(&[0]),
        Some(v) => {
            h.update(&[1]);
            h.update(&v.to_le_bytes());
        }
    }
}

fn encode_scope_addr(addr: ScopeAddr, h: &mut FingerprintBuilder) {
    let tag = match addr {
        ScopeAddr::Native => 0u8,
        ScopeAddr::U32 => 1u8,
        ScopeAddr::U16 => 2u8,
    };
    h.update(&[tag]);
}

fn encode_scope_addr_spec(spec: crate::ty::ScopeAddrSpec, h: &mut FingerprintBuilder) {
    match spec {
        crate::ty::ScopeAddrSpec::Concrete(a) => {
            h.update(&[0]);
            encode_scope_addr(a, h);
        }
        crate::ty::ScopeAddrSpec::Param(i) => {
            h.update(&[1]);
            h.update(&i.to_le_bytes());
        }
        crate::ty::ScopeAddrSpec::Var(v) => {
            h.update(&[2]);
            hash_str(h, &format!("{v:?}"));
        }
    }
}

fn encode_closure_kind(kind: zil_ir::body::ClosureKind, h: &mut FingerprintBuilder) {
    let tag = match kind {
        zil_ir::body::ClosureKind::FnOnce => 0u8,
        zil_ir::body::ClosureKind::FnMut => 1u8,
        zil_ir::body::ClosureKind::Fn => 2u8,
    };
    h.update(&[tag]);
}

fn encode_trait_ref_structural(
    tr: TraitRef,
    trait_args: &[Ty],
    trait_regions: &[Option<u32>],
    assoc_bindings: &[(String, Ty)],
    items: &Items<'_>,
    types: &Types,
    h: &mut FingerprintBuilder,
) {
    h.update(&[0xE0]);
    hash_str(h, &qualified_trait_name(tr, items));
    h.update(&(trait_regions.len() as u64).to_le_bytes());
    for &r in trait_regions {
        encode_opt_u32(r, h);
    }
    h.update(&(trait_args.len() as u64).to_le_bytes());
    for &a in trait_args {
        encode_ty_structural(a, items, types, h);
    }
    let mut sorted_assoc: Vec<(&str, Fingerprint)> = assoc_bindings
        .iter()
        .map(|(n, t)| (n.as_str(), canonical_ty_digest(*t, items, types)))
        .collect();
    sorted_assoc.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.0.cmp(&b.1.0)));
    h.update(&(sorted_assoc.len() as u64).to_le_bytes());
    for (n, dig) in sorted_assoc {
        hash_str(h, n);
        h.update(&dig.0);
    }
}

fn canonical_trait_ref_digest(
    tr: TraitRef,
    trait_args: &[Ty],
    trait_regions: &[Option<u32>],
    assoc_bindings: &[(String, Ty)],
    items: &Items<'_>,
    types: &Types,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-trait-ref-struct-v1\0");
    encode_trait_ref_structural(
        tr,
        trait_args,
        trait_regions,
        assoc_bindings,
        items,
        types,
        &mut h,
    );
    h.digest()
}

/// Computes a collision-resistant structural digest of the resolved canonical type tree.
/// Every constructor tag, child count/boundary, permission (`^`/`~`/`^&`/`~&`), region,
/// nominal identity, and function effect (`with sync, trust`) is encoded in prefix order
/// so distinct type trees never collapse (for example `(i32!E)^` vs `i32!E^`,
/// `(i32!E)!F` vs `i32!(E!F)`, and `(fn()->i32)^` vs `fn()->i32^`).
pub(crate) fn canonical_ty_digest(ty: Ty, items: &Items<'_>, types: &Types) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-ty-struct-v1\0");
    encode_ty_structural(ty, items, types, &mut h);
    h.digest()
}

fn encode_ty_structural(ty: Ty, items: &Items<'_>, types: &Types, h: &mut FingerprintBuilder) {
    let ty = types.shallow(ty);
    match types.data(ty) {
        TyData::Unit => h.update(&[0x01]),
        TyData::Bool => h.update(&[0x02]),
        TyData::Never => h.update(&[0x03]),
        TyData::Int(i) => {
            let tag = match i {
                zil_ir::body::IntTy::I8 => 0u8,
                zil_ir::body::IntTy::I16 => 1,
                zil_ir::body::IntTy::I32 => 2,
                zil_ir::body::IntTy::I64 => 3,
                zil_ir::body::IntTy::Isize => 4,
                zil_ir::body::IntTy::U8 => 5,
                zil_ir::body::IntTy::U16 => 6,
                zil_ir::body::IntTy::U32 => 7,
                zil_ir::body::IntTy::U64 => 8,
                zil_ir::body::IntTy::Usize => 9,
            };
            h.update(&[0x04, tag]);
        }
        TyData::Float(f) => {
            let tag = match f {
                zil_ir::body::FloatTy::F32 => 0u8,
                zil_ir::body::FloatTy::F64 => 1,
            };
            h.update(&[0x05, tag]);
        }
        TyData::Param(i) => {
            h.update(&[0x06]);
            h.update(&i.to_le_bytes());
        }
        TyData::SelfParam => h.update(&[0x07]),
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            h.update(&[0x08]);
            encode_opt_u32(*region, h);
            h.update(&[u8::from(*mutable)]);
            encode_ty_structural(*pointee, items, types, h);
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            h.update(&[0x09]);
            encode_opt_u32(*scope, h);
            encode_scope_addr_spec(*addr, h);
            encode_ty_structural(*pointee, items, types, h);
        }
        TyData::RawPtr { write, pointee } => {
            h.update(&[0x0A, u8::from(*write)]);
            encode_ty_structural(*pointee, items, types, h);
        }
        TyData::Tuple(elems) => {
            h.update(&[0x0B]);
            h.update(&(elems.len() as u64).to_le_bytes());
            for &e in elems {
                encode_ty_structural(e, items, types, h);
            }
        }
        TyData::ErrorUnion { ok, err } => {
            h.update(&[0x0C]);
            encode_ty_structural(*ok, items, types, h);
            encode_ty_structural(*err, items, types, h);
        }
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            h.update(&[0x0D, u8::from(adt.0 > 4)]);
            hash_str(h, &qualified_adt_name(*adt, items));
            h.update(&(regions.len() as u64).to_le_bytes());
            for (ri, &r) in regions.iter().enumerate() {
                encode_opt_u32(r, h);
                let sa = scope_addrs
                    .get(ri)
                    .copied()
                    .unwrap_or(crate::ty::ScopeAddrSpec::NATIVE);
                encode_scope_addr_spec(sa, h);
            }
            h.update(&(args.len() as u64).to_le_bytes());
            for &a in args {
                encode_ty_structural(a, items, types, h);
            }
        }
        TyData::Opaque(k) => {
            h.update(&[0x0E]);
            match k {
                OpaqueKind::Mutex(t) => {
                    h.update(&[0]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::MutexGuard(t) => {
                    h.update(&[1]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::ForeignHandle => h.update(&[2]),
                OpaqueKind::CVoid => h.update(&[3]),
                OpaqueKind::ForeignCallback { params, result } => {
                    h.update(&[4]);
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        encode_ty_structural(p, items, types, h);
                    }
                    encode_ty_structural(*result, items, types, h);
                }
                OpaqueKind::SyncCell(sc) => {
                    let sct = match sc {
                        zil_ir::body::SyncCellKind::I32 => 0u8,
                        zil_ir::body::SyncCellKind::I64 => 1,
                        zil_ir::body::SyncCellKind::Usize => 2,
                    };
                    h.update(&[5, sct]);
                }
                OpaqueKind::ScopeArena(addr) => {
                    h.update(&[6]);
                    encode_scope_addr_spec(*addr, h);
                }
                OpaqueKind::Pool(t) => {
                    h.update(&[7]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::PoolKey(r) => {
                    h.update(&[8]);
                    encode_opt_u32(*r, h);
                }
                OpaqueKind::Cell(t) => {
                    h.update(&[9]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::Vec(t) => {
                    h.update(&[10]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::VecIntoIter(t) => {
                    h.update(&[11]);
                    encode_ty_structural(*t, items, types, h);
                }
                OpaqueKind::AsyncTaskScope(r) => {
                    h.update(&[12]);
                    encode_opt_u32(*r, h);
                }
                OpaqueKind::AsyncTask { region, result } => {
                    h.update(&[13]);
                    encode_opt_u32(*region, h);
                    encode_ty_structural(*result, items, types, h);
                }
                OpaqueKind::AsyncTaskGroup => h.update(&[14]),
                OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                } => {
                    h.update(&[15]);
                    encode_opt_u32(*region, h);
                    hash_str(h, &items.fns[target_fn.0 as usize].name);
                    h.update(&(type_args.len() as u64).to_le_bytes());
                    for &a in type_args {
                        encode_ty_structural(a, items, types, h);
                    }
                    h.update(&(params.len() as u64).to_le_bytes());
                    for &p in params {
                        encode_ty_structural(p, items, types, h);
                    }
                    encode_ty_structural(*result, items, types, h);
                }
            }
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            h.update(&[0x0F, u8::from(*requires_trust), u8::from(*sync_only)]);
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                encode_ty_structural(p, items, types, h);
            }
            encode_ty_structural(*result, items, types, h);
        }
        TyData::OpaqueReturn { owner, owner_args } => {
            h.update(&[0x10]);
            hash_str(h, &items.fns[owner.0 as usize].name);
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                encode_ty_structural(a, items, types, h);
            }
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
            h.update(&[0x11]);
            hash_str(h, &items.fns[owner.0 as usize].name);
            encode_closure_kind(*kind, h);
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                encode_ty_structural(a, items, types, h);
            }
            h.update(&(owner_scope_addrs.len() as u64).to_le_bytes());
            for &a in owner_scope_addrs {
                encode_scope_addr(a, h);
            }
            h.update(&(owner_scope_eq.len() as u64).to_le_bytes());
            for &eq in owner_scope_eq {
                h.update(&eq.to_le_bytes());
            }
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                encode_ty_structural(p, items, types, h);
            }
            encode_ty_structural(*result, items, types, h);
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
            h.update(&[0x12]);
            hash_str(h, &items.fns[owner.0 as usize].name);
            h.update(&id.0.to_le_bytes());
            encode_closure_kind(*kind, h);
            h.update(&(owner_args.len() as u64).to_le_bytes());
            for &a in owner_args {
                encode_ty_structural(a, items, types, h);
            }
            h.update(&(owner_scope_addrs.len() as u64).to_le_bytes());
            for &a in owner_scope_addrs {
                encode_scope_addr(a, h);
            }
            h.update(&(owner_scope_eq.len() as u64).to_le_bytes());
            for &eq in owner_scope_eq {
                h.update(&eq.to_le_bytes());
            }
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                encode_ty_structural(p, items, types, h);
            }
            encode_ty_structural(*result, items, types, h);
        }
        TyData::Array { element, length } => {
            h.update(&[0x13]);
            h.update(&length.to_le_bytes());
            encode_ty_structural(*element, items, types, h);
        }
        TyData::ArrayConst { element, length } => {
            h.update(&[0x14]);
            encode_ty_structural(*length, items, types, h);
            encode_ty_structural(*element, items, types, h);
        }
        TyData::Slice(element) => {
            h.update(&[0x15]);
            encode_ty_structural(*element, items, types, h);
        }
        TyData::Union { members, dedup: _ } => {
            h.update(&[0x16]);
            let mut mdigs: Vec<[u8; 32]> = members
                .iter()
                .map(|&m| canonical_ty_digest(m, items, types).0)
                .collect();
            mdigs.sort();
            h.update(&(mdigs.len() as u64).to_le_bytes());
            for d in mdigs {
                h.update(&d);
            }
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => {
            h.update(&[0x17]);
            encode_trait_ref_structural(
                *trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                items,
                types,
                h,
            );
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            h.update(&[0x18]);
            encode_closure_kind(*kind, h);
            h.update(&(params.len() as u64).to_le_bytes());
            for &p in params {
                encode_ty_structural(p, items, types, h);
            }
            encode_ty_structural(*result, items, types, h);
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => {
            h.update(&[0x19]);
            encode_trait_ref_structural(
                *trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                items,
                types,
                h,
            );
            match context {
                None => h.update(&[0]),
                Some(c) => {
                    h.update(&[1]);
                    encode_ty_structural(*c, items, types, h);
                }
            }
        }
        TyData::Assoc {
            base,
            trait_ref,
            name,
        } => {
            h.update(&[0x1A]);
            encode_ty_structural(*base, items, types, h);
            match trait_ref {
                None => h.update(&[0]),
                Some(tr) => {
                    h.update(&[1]);
                    hash_str(h, &qualified_trait_name(*tr, items));
                }
            }
            hash_str(h, name);
        }
        TyData::ConstParam(i) => {
            h.update(&[0x1B]);
            h.update(&i.to_le_bytes());
        }
        TyData::ConstU32(n) => {
            h.update(&[0x1C]);
            h.update(&n.to_le_bytes());
        }
        TyData::Type => h.update(&[0x1D]),
        TyData::Var(v) => {
            h.update(&[0x1E]);
            hash_str(h, &format!("{v:?}"));
        }
        TyData::Error => h.update(&[0x1F]),
    }
}

fn format_ty_canonical(ty: Ty, items: &Items<'_>, types: &Types) -> String {
    let ty = types.shallow(ty);
    match types.data(ty) {
        TyData::Unit => "()".to_string(),
        TyData::Bool => "bool".to_string(),
        TyData::Never => "never".to_string(),
        TyData::Int(i) => format!("{i:?}"),
        TyData::Float(f) => format!("{f:?}"),
        TyData::Param(i) => format!("T{i}"),
        TyData::SelfParam => "Self".to_string(),
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            let sigil = if *mutable { "~" } else { "^" };
            let r = region.map(|i| format!("r{i}")).unwrap_or_default();
            format!(
                "{}{sigil}{r}",
                format_ty_postfix_base(*pointee, items, types)
            )
        }
        TyData::ScopePtr {
            scope,
            pointee,
            addr,
        } => {
            let r = scope.map(|i| format!("r{i}")).unwrap_or_default();
            format!(
                "{}@{r}:{addr:?}",
                format_ty_postfix_base(*pointee, items, types)
            )
        }
        TyData::RawPtr { write, pointee } => {
            let sigil = if *write { "~&" } else { "^&" };
            format!("{}{sigil}", format_ty_postfix_base(*pointee, items, types))
        }
        TyData::Tuple(elems) => {
            let parts: Vec<String> = elems
                .iter()
                .map(|e| format_ty_canonical(*e, items, types))
                .collect();
            format!("({})", parts.join(","))
        }
        TyData::ErrorUnion { ok, err } => format!(
            "{}!{}",
            format_ty_error_operand(*ok, items, types),
            format_ty_error_operand(*err, items, types)
        ),
        TyData::Adt {
            adt, args, regions, ..
        } => {
            let name = items.adt(*adt).name.clone();
            if args.is_empty() && regions.is_empty() {
                name
            } else {
                let mut parts: Vec<String> = regions
                    .iter()
                    .map(|r| r.map(|i| format!("@r{i}")).unwrap_or_else(|| "@_".into()))
                    .collect();
                parts.extend(args.iter().map(|a| format_ty_canonical(*a, items, types)));
                format!("{name}<{}>", parts.join(","))
            }
        }
        TyData::Opaque(k) => match k {
            OpaqueKind::Mutex(t) => format!("Mutex<{}>", format_ty_canonical(*t, items, types)),
            OpaqueKind::MutexGuard(t) => {
                format!("MutexGuard<{}>", format_ty_canonical(*t, items, types))
            }
            OpaqueKind::ForeignHandle => "c_handle".to_string(),
            OpaqueKind::CVoid => "c_void".to_string(),
            OpaqueKind::ForeignCallback { params, result } => {
                let ps: Vec<String> = params
                    .iter()
                    .map(|p| format_ty_canonical(*p, items, types))
                    .collect();
                format!(
                    "extern_fn({})->{}",
                    ps.join(","),
                    format_ty_canonical(*result, items, types)
                )
            }
            OpaqueKind::SyncCell(sc) => format!("Atomic{sc:?}"),
            OpaqueKind::ScopeArena(addr) => format!("ScopeArena<{addr:?}>"),
            OpaqueKind::Pool(t) => format!("Pool<{}>", format_ty_canonical(*t, items, types)),
            OpaqueKind::PoolKey(r) => match r {
                Some(i) => format!("Key<@r{i}>"),
                None => "Key".to_string(),
            },
            OpaqueKind::Cell(t) => format!("Cell<{}>", format_ty_canonical(*t, items, types)),
            OpaqueKind::Vec(t) => format!("Vec<{}>", format_ty_canonical(*t, items, types)),
            OpaqueKind::VecIntoIter(t) => {
                format!("VecIntoIter<{}>", format_ty_canonical(*t, items, types))
            }
            OpaqueKind::AsyncTaskScope(r) => match r {
                Some(i) => format!("TaskScope<@r{i}>"),
                None => "TaskScope".to_string(),
            },
            OpaqueKind::AsyncTask { region, result } => {
                let r = region.map(|i| format!("@r{i},")).unwrap_or_default();
                format!("Task<{r}{}>", format_ty_canonical(*result, items, types))
            }
            OpaqueKind::AsyncTaskGroup => "TaskGroup".to_string(),
            OpaqueKind::AsyncTaskReservation {
                region,
                params,
                result,
                ..
            } => {
                let r = region.map(|i| format!("@r{i},")).unwrap_or_default();
                let ps: Vec<String> = params
                    .iter()
                    .map(|p| format_ty_canonical(*p, items, types))
                    .collect();
                format!(
                    "TaskReservation<{r}({})->{}>",
                    ps.join(","),
                    format_ty_canonical(*result, items, types)
                )
            }
        },
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            let ps: Vec<String> = params
                .iter()
                .map(|p| format_ty_canonical(*p, items, types))
                .collect();
            let mut s = format!(
                "fn({})->{}",
                ps.join(","),
                format_ty_canonical(*result, items, types)
            );
            if *sync_only || *requires_trust {
                s.push_str(" with ");
                if *sync_only {
                    s.push_str("sync");
                    if *requires_trust {
                        s.push(',');
                    }
                }
                if *requires_trust {
                    s.push_str("trust");
                }
            }
            s
        }
        TyData::OpaqueReturn { .. } => "#opaque".to_string(),
        TyData::ImplCallable { .. } => "#opaque_callable".to_string(),
        TyData::Array { element, length } => {
            format!("[{};{length}]", format_ty_canonical(*element, items, types))
        }
        TyData::Slice(element) => format!("[{}]", format_ty_canonical(*element, items, types)),
        TyData::Union { members: ts, .. } => {
            let mut parts: Vec<String> = ts
                .iter()
                .map(|t| format_ty_canonical(*t, items, types))
                .collect();
            parts.sort();
            format!("({})", parts.join("|"))
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
        } => format!(
            "dyn {}",
            format_trait_ref_canonical(
                *trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                items,
                types
            )
        ),
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            let label = match kind {
                zil_ir::body::ClosureKind::Fn => "dyn Fn^",
                zil_ir::body::ClosureKind::FnMut => "dyn Fn~",
                zil_ir::body::ClosureKind::FnOnce => "dyn Fn",
            };
            let ps: Vec<String> = params
                .iter()
                .map(|p| format_ty_canonical(*p, items, types))
                .collect();
            format!(
                "{label}({})->{}",
                ps.join(","),
                format_ty_canonical(*result, items, types)
            )
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            trait_regions,
            assoc_bindings,
            context,
        } => {
            let ctx = context
                .map(|c| format!(",{}", format_ty_canonical(c, items, types)))
                .unwrap_or_default();
            format!(
                "Box<dyn {}{ctx}>",
                format_trait_ref_canonical(
                    *trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    items,
                    types
                )
            )
        }
        TyData::Assoc {
            base,
            trait_ref,
            name,
        } => {
            if let Some(tr) = trait_ref {
                format!(
                    "<{base} as {tr_name}>.{name}",
                    base = format_ty_canonical(*base, items, types),
                    tr_name = qualified_trait_name(*tr, items)
                )
            } else {
                format!("{}.{name}", format_ty_postfix_base(*base, items, types))
            }
        }
        TyData::ArrayConst { element, length } => {
            format!(
                "[{};{}]",
                format_ty_canonical(*element, items, types),
                format_ty_canonical(*length, items, types)
            )
        }
        other @ (TyData::Closure { .. }
        | TyData::ConstParam(_)
        | TyData::ConstU32(_)
        | TyData::Type
        | TyData::Var(_)
        | TyData::Error) => format!("{other:?}"),
    }
}

fn callable_kind_rank(kind: zil_ir::body::ClosureKind) -> EffectiveCallableKind {
    match kind {
        zil_ir::body::ClosureKind::FnOnce => EffectiveCallableKind::Once,
        zil_ir::body::ClosureKind::FnMut => EffectiveCallableKind::Mut,
        zil_ir::body::ClosureKind::Fn => EffectiveCallableKind::Shared,
    }
}

fn qualified_trait_name(tr: TraitRef, items: &Items<'_>) -> String {
    let decl = items.trait_decl(tr);
    let mod_path = &items.modules[decl.module.0 as usize].path;
    if mod_path.is_empty() || decl.name.contains('.') {
        decl.name.clone()
    } else {
        format!("{mod_path}.{}", decl.name)
    }
}

fn format_trait_ref_canonical(
    tr: TraitRef,
    trait_args: &[Ty],
    trait_regions: &[Option<u32>],
    assoc_bindings: &[(String, Ty)],
    items: &Items<'_>,
    types: &Types,
) -> String {
    let qname = qualified_trait_name(tr, items);
    let mut parts: Vec<String> = trait_regions
        .iter()
        .map(|r| r.map(|i| format!("@r{i}")).unwrap_or_else(|| "@_".into()))
        .collect();
    parts.extend(
        trait_args
            .iter()
            .map(|a| format_ty_canonical(*a, items, types)),
    );
    let mut assoc: Vec<String> = assoc_bindings
        .iter()
        .map(|(n, t)| format!("{n}={}", format_ty_canonical(*t, items, types)))
        .collect();
    assoc.sort();
    parts.extend(assoc);
    if parts.is_empty() {
        qname
    } else {
        format!("{qname}<{}>", parts.join(","))
    }
}

fn extract_generic_bound(
    g: &items::GenericInfo,
    items: &Items<'_>,
    types: &mut Types,
) -> EffectiveGenericBound {
    let mut trait_pairs: Vec<(Fingerprint, String)> = g
        .traits
        .iter()
        .map(|tb| {
            let norm_args: Vec<Ty> = tb
                .trait_args
                .iter()
                .map(|&a| items.normalize_ty(a, types))
                .collect();
            let norm_assoc: Vec<(String, Ty)> = tb
                .assoc_bindings
                .iter()
                .map(|(n, t)| (n.clone(), items.normalize_ty(*t, types)))
                .collect();
            let dig = canonical_trait_ref_digest(
                tb.trait_ref,
                &norm_args,
                &[],
                &norm_assoc,
                items,
                types,
            );
            let disp = format_trait_ref_canonical(
                tb.trait_ref,
                &norm_args,
                &[],
                &norm_assoc,
                items,
                types,
            );
            (dig, disp)
        })
        .collect();
    trait_pairs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.0.cmp(&b.0.0)));
    trait_pairs.dedup_by(|a, b| a.0 == b.0);
    let traits: Vec<String> = trait_pairs.iter().map(|(_, s)| s.clone()).collect();
    let mut trait_digests: Vec<Fingerprint> = trait_pairs.iter().map(|(d, _)| *d).collect();
    trait_digests.sort_by_key(|a| a.0);
    let callable = g.callable.as_ref().map(|(kind, params, result)| {
        let norm_ps: Vec<Ty> = params
            .iter()
            .map(|&p| items.normalize_ty(p, types))
            .collect();
        let norm_r = items.normalize_ty(*result, types);
        EffectiveCallableBound {
            kind: callable_kind_rank(*kind),
            params: norm_ps
                .iter()
                .map(|&p| format_ty_canonical(p, items, types))
                .collect(),
            param_type_digests: norm_ps
                .iter()
                .map(|&p| canonical_ty_digest(p, items, types))
                .collect(),
            result: format_ty_canonical(norm_r, items, types),
            result_type_digest: canonical_ty_digest(norm_r, items, types),
        }
    });
    let norm_const = g.const_ty.map(|t| items.normalize_ty(t, types));
    EffectiveGenericBound {
        copy: g.copy,
        maybe_linear: g.maybe_linear,
        send: g.send,
        share: g.share,
        const_ty: norm_const.map(|t| format_ty_canonical(t, items, types)),
        const_ty_digest: norm_const.map(|t| canonical_ty_digest(t, items, types)),
        callable,
        traits,
        trait_digests,
    }
}

#[cfg(test)]
mod domain_borrow_bench {
    use super::*;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::Instant;
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .canonicalize()
            .expect("canonical repo root")
    }

    struct LoadedGraph {
        paths: Vec<String>,
        sources: Vec<String>,
        asts: Vec<ast::Module>,
    }

    fn load_graph_from_files(
        root_dir: &Path,
        std_dir: &Path,
        entries: &[(&str, PathBuf)],
    ) -> LoadedGraph {
        let mut idx_by_path: HashMap<String, usize> = HashMap::new();
        let mut paths: Vec<String> = Vec::new();
        let mut sources: Vec<String> = Vec::new();
        let mut asts: Vec<ast::Module> = Vec::new();
        let mut queue: Vec<(String, PathBuf)> = entries
            .iter()
            .map(|(p, f)| ((*p).to_string(), f.clone()))
            .collect();

        while let Some((mod_path, file_path)) = queue.pop() {
            if idx_by_path.contains_key(&mod_path) {
                continue;
            }
            let src = std::fs::read_to_string(&file_path)
                .unwrap_or_else(|e| panic!("read {}: {e}", file_path.display()));
            let id = paths.len();
            let su = SourceUnit::new(FileId(id as u32), ModuleId(id as u32), &mod_path, &src);
            let parsed = zil_syntax::parse(&su);
            assert!(
                parsed.diagnostics.is_empty(),
                "parse failed for {}: {:?}",
                file_path.display(),
                parsed.diagnostics
            );
            let mut imports = Vec::new();
            for item in &parsed.module.items {
                if let ast::ItemKind::Import(imp) = &item.kind {
                    let segs: Vec<&str> = imp.path.iter().map(String::as_str).collect();
                    if segs.is_empty() || segs[0] == "meta" {
                        continue;
                    }
                    let joined = segs.join(".");
                    let resolved = if segs[0] == "std" && segs.len() >= 2 {
                        let mut p = std_dir.to_path_buf();
                        for s in &segs[1..] {
                            p.push(s);
                        }
                        p.set_extension("zil");
                        p
                    } else {
                        let mut p = root_dir.to_path_buf();
                        for s in &segs {
                            p.push(s);
                        }
                        p.set_extension("zil");
                        p
                    };
                    if resolved.exists() {
                        imports.push((joined, resolved));
                    }
                }
            }
            idx_by_path.insert(mod_path.clone(), id);
            paths.push(mod_path);
            sources.push(src);
            asts.push(parsed.module);
            for imp in imports {
                if !idx_by_path.contains_key(&imp.0) {
                    queue.push(imp);
                }
            }
        }

        LoadedGraph {
            paths,
            sources,
            asts,
        }
    }

    fn load_inline_with_std(std_dir: &Path, mod_path: &str, src: &str) -> LoadedGraph {
        let su = SourceUnit::new(FileId(0), ModuleId(0), mod_path, src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse failed for {mod_path}: {:?}",
            parsed.diagnostics
        );
        let mut extra_entries = Vec::new();
        for item in &parsed.module.items {
            if let ast::ItemKind::Import(imp) = &item.kind {
                let segs: Vec<&str> = imp.path.iter().map(String::as_str).collect();
                if segs.len() >= 2 && segs[0] == "std" {
                    let mut p = std_dir.to_path_buf();
                    for s in &segs[1..] {
                        p.push(s);
                    }
                    p.set_extension("zil");
                    if p.exists() {
                        extra_entries.push((segs.join("."), p));
                    }
                }
            }
        }
        let mut g = LoadedGraph {
            paths: vec![mod_path.to_string()],
            sources: vec![src.to_string()],
            asts: vec![parsed.module],
        };
        if !extra_entries.is_empty() {
            let entry_refs: Vec<(&str, PathBuf)> = extra_entries
                .iter()
                .map(|(p, f)| (p.as_str(), f.clone()))
                .collect();
            let deps = load_graph_from_files(std_dir, std_dir, &entry_refs);
            g.paths.extend(deps.paths);
            g.sources.extend(deps.sources);
            g.asts.extend(deps.asts);
        }
        g
    }

    fn bench_workload(name: &str, graph: &LoadedGraph, target_path: &str, iters: usize) {
        let target_idx = graph
            .paths
            .iter()
            .position(|p| p == target_path)
            .unwrap_or_else(|| panic!("target {target_path} not found in {:?}", graph.paths));
        let inputs: Vec<ModuleInput<'_>> = graph
            .paths
            .iter()
            .zip(&graph.asts)
            .map(|(path, ast)| ModuleInput {
                path: path.clone(),
                ast,
                resolved_imports: None,
            })
            .collect();
        let target_src = &graph.sources[target_idx];

        // Warmup run + capture fingerprint & dep count.
        let sig = extract_effective_signature(&inputs, target_idx, target_src)
            .unwrap_or_else(|e| panic!("extract_effective_signature failed for {name}: {e:?}"));
        let fp = sig.fingerprint();
        let dep_count: usize = sig
            .functions
            .values()
            .map(|f| f.domain_borrow_deps.len())
            .sum();

        let mut total_ns_sum = 0u128;
        let mut domain_ns_sum = 0u128;
        let mut cfg_ns_sum = 0u128;
        let mut fp_ns_sum = 0u128;
        let mut last_timing = crate::domain_borrow_deps::DomainAnalysisTiming::default();

        for _ in 0..iters {
            crate::domain_borrow_deps::LAST_DOMAIN_TIMING.with(|c| {
                c.set(crate::domain_borrow_deps::DomainAnalysisTiming::default());
            });
            let t0 = Instant::now();
            let s = extract_effective_signature(&inputs, target_idx, target_src)
                .expect("extract_effective_signature");
            let dt = t0.elapsed().as_nanos();
            assert_eq!(s.fingerprint(), fp);
            let timing = crate::domain_borrow_deps::LAST_DOMAIN_TIMING.with(|c| c.get());
            total_ns_sum += dt;
            domain_ns_sum += timing.total_ns;
            cfg_ns_sum += timing.cfg_build_ns;
            fp_ns_sum += timing.fixpoint_ns;
            last_timing = timing;
        }

        let total_ms = (total_ns_sum as f64) / (iters as f64) / 1e6;
        let domain_ms = (domain_ns_sum as f64) / (iters as f64) / 1e6;
        let cfg_ms = (cfg_ns_sum as f64) / (iters as f64) / 1e6;
        let fp_ms = (fp_ns_sum as f64) / (iters as f64) / 1e6;
        let share = if total_ms > 0.0 {
            100.0 * domain_ms / total_ms
        } else {
            0.0
        };
        let fp_hex = format!("{fp:?}");
        let fp_short = &fp_hex[..fp_hex.len().min(20)];
        println!(
            "{name:<26} | total={total_ms:7.3}ms | domain={domain_ms:7.3}ms ({share:5.1}%) | cfg={cfg_ms:6.3}ms fp={fp_ms:6.3}ms | iters={:2} fns={:3} cfgs={:3} live={:3} | pub_fns={:3} deps={:2} | fp={fp_short}",
            last_timing.fixpoint_iters,
            last_timing.total_fns,
            last_timing.cfgs_built,
            last_timing.liveness_runs,
            sig.functions.len(),
            dep_count,
        );
    }

    #[test]
    #[ignore]
    fn bench_domain_borrow_deps_compile_cost() {
        let root = repo_root();
        let std_dir = root.join("lib/std");
        let zui_dir = root.join("examples/mainline/zui-vlist");

        println!("=== domain_borrow_deps compile-cost benchmark ===");

        // 1. Stdlib heavy modules
        for (label, mpath, file) in [
            ("std.iter", "std.iter", std_dir.join("iter.zil")),
            (
                "std.pod_hash_map",
                "std.pod_hash_map",
                std_dir.join("pod_hash_map.zil"),
            ),
            ("std.net", "std.net", std_dir.join("net.zil")),
            ("std.task", "std.task", std_dir.join("task.zil")),
        ] {
            let g = load_graph_from_files(&std_dir, &std_dir, &[(mpath, file)]);
            bench_workload(label, &g, mpath, 15);
        }

        // 2. Real app: zui-vlist (all modules in the full module graph)
        let zui_graph =
            load_graph_from_files(&zui_dir, &std_dir, &[("main", zui_dir.join("main.zil"))]);
        for mpath in ["event_loop", "model", "search", "layout"] {
            bench_workload(&format!("zui-vlist::{mpath}"), &zui_graph, mpath, 15);
        }

        // 3. Deep 18-layer iterator / generic pipeline stress
        let iter18_src = r#"
import std.iter;

pub struct RangeIter {
    pub cur: i64,
    pub end: i64,
}

impl iter.Iterator for RangeIter {
    type Item = i64;
    fn next(self~) -> Option<i64> {
        if self.cur < self.end {
            let v = self.cur;
            self.cur += 1;
            return Option.Some(v);
        }
        return Option.None();
    }
}

pub fn deep_pipeline_sum(n: i64) -> i64 {
    let d0 = RangeIter { cur: 0, end: n };
    let d1 = iter.map(d0, (v: i64) => v + 1);
    let d2 = iter.map(d1, (v: i64) => v + 1);
    let d3 = iter.map(d2, (v: i64) => v + 1);
    let d4 = iter.map(d3, (v: i64) => v + 1);
    let d5 = iter.map(d4, (v: i64) => v + 1);
    let d6 = iter.map(d5, (v: i64) => v + 1);
    let d7 = iter.map(d6, (v: i64) => v + 1);
    let d8 = iter.map(d7, (v: i64) => v + 1);
    let d9 = iter.map(d8, (v: i64) => v + 1);
    let d10 = iter.map(d9, (v: i64) => v + 1);
    let d11 = iter.map(d10, (v: i64) => v + 1);
    let d12 = iter.map(d11, (v: i64) => v + 1);
    let d13 = iter.map(d12, (v: i64) => v + 1);
    let d14 = iter.map(d13, (v: i64) => v + 1);
    let d15 = iter.map(d14, (v: i64) => v + 1);
    let d16 = iter.map(d15, (v: i64) => v + 1);
    let d17 = iter.map(d16, (v: i64) => v + 1);
    let d18 = iter.map(d17, (v: i64) => v + 1);
    var acc: i64 = 0;
    for x in d18 {
        acc += x;
    }
    return acc;
}

pub struct State {
    pub bias: i64,
}

pub fn deep_pipeline_scoped<@w>(s: State@w, n: i64) -> i64 with @w^ {
    let d0 = RangeIter { cur: 0, end: n };
    let d1 = iter.map(d0, (v: i64) => v + 1);
    let d2 = iter.map(d1, (v: i64) => v + 1);
    let d3 = iter.map(d2, (v: i64) => v + 1);
    let d4 = iter.map(d3, (v: i64) => v + 1);
    let d5 = iter.map(d4, (v: i64) => v + 1);
    let d6 = iter.map(d5, (v: i64) => v + 1);
    let d7 = iter.map(d6, (v: i64) => v + 1);
    let d8 = iter.map(d7, (v: i64) => v + 1);
    let d9 = iter.map(d8, (v: i64) => v + 1);
    let d10 = iter.map(d9, (v: i64) => v + 1);
    let d11 = iter.map(d10, (v: i64) => v + 1);
    let d12 = iter.map(d11, (v: i64) => v + 1);
    let d13 = iter.map(d12, (v: i64) => v + 1);
    let d14 = iter.map(d13, (v: i64) => v + 1);
    let d15 = iter.map(d14, (v: i64) => v + 1);
    let d16 = iter.map(d15, (v: i64) => v + 1);
    let d17 = iter.map(d16, (v: i64) => v + 1);
    let d18 = iter.map(d17, (v: i64) => v + 1);
    let r = s.bias^;
    yield_now();
    var acc: i64 = r.*;
    for x in d18 {
        acc += x;
    }
    return acc;
}
"#;
        let iter18_g = load_inline_with_std(&std_dir, "iter18_stress", iter18_src);
        bench_workload("iter18_pipeline_stress", &iter18_g, "iter18_stress", 10);

        // 4. Serial scope functions (unwind/defer/break/continue/try/task_scope + interproc corpus)
        let serial_corpus = r#"
pub struct State { pub count: i64, }
pub struct Err {}

fn pause_ok() -> i64!Err {
    yield_now();
    return 1i64;
}

fn pause_err() -> i64!Err {
    yield_now();
    return .err(Err {});
}

fn helper_borrow<@w>(s: State@w) -> i64^ with @w^ {
    return s.count^;
}

fn helper_crossing<@w>(s: State@w) -> i64 with @w^ {
    let r = helper_borrow(s);
    yield_now();
    return r.*;
}

pub fn natural_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    if true {
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
    }
    return result;
}

pub fn natural_scalar<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    if true {
        let v = s.count;
        defer { result = v; }
        yield_now();
    }
    return result;
}

pub fn break_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    loop {
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
        break;
    }
    return result;
}

pub fn continue_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    var i: i64 = 0;
    while i < 1 {
        i += 1;
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
        continue;
    }
    return result;
}

pub fn try_borrow<@w>(s: State@w) -> i64!Err with @w^ {
    var result: i64 = 0;
    if true {
        let r = s.count^;
        defer { result = r.*; }
        let _ = pause_err()!;
    }
    return result;
}

pub fn try_scalar<@w>(s: State@w) -> i64!Err with @w^ {
    var result: i64 = 0;
    if true {
        let v = s.count;
        defer { result = v; }
        let _ = pause_ok()!;
    }
    return result;
}

pub fn task_scope_then_defer_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    ts: {
        let r = s.count^;
        defer { result = r.*; }
        let _ = go@ts () => { yield_now() };
    }
    return result;
}

pub fn interproc_crossing<@w>(s: State@w) -> i64 with @w^ {
    return helper_crossing(s);
}

pub fn generic_pass<T>(x: T) {
    yield_now();
    let _ = x;
}
"#;
        let serial_g = load_inline_with_std(&std_dir, "serial_corpus", serial_corpus);
        bench_workload("serial_scope_corpus", &serial_g, "serial_corpus", 30);
    }
}
