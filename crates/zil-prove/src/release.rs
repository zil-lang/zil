//! Public Commitment Compatibility (§7.3) and Release Required-Set Reconciliation `B ⊆ C` (§7.4).
//!
//! Core soundness invariants:
//! 1. **Immutable Reviewed Baseline (`B`)**: The release required set `B` comes ONLY from an
//!    independently reviewed immutable baseline manifest — NEVER narrowed by CLI target filters,
//!    current source deletions, or local config overrides.
//! 2. **No Count Substitution**: Candidate evidence `C` is indexed by unique obligation ID; two
//!    proofs of `A` can NEVER satisfy missing `B`.
//! 3. **Exact Configuration, Freshness, Policy, & Assumption Binding**: Every required obligation
//!    `req ∈ B` must match `target_pointer_width`, be freshly verified or replayed with a valid
//!    dependency closure, meet or exceed `req.min_policy`, use only assumptions permitted by
//!    `req.allowed_assumptions`, and satisfy non-vacuity if required.
//! 4. **Public Compatibility (§7.3)**: When a public obligation's proposition/precondition changes,
//!    compatibility requires identical signature, precondition weakening (`old_req ⇒ new_req`),
//!    postcondition strengthening (`(old_req ∧ new_ens) ⇒ old_ens`), non-stronger env/writes/exits,
//!    non-weakened policy/assumptions, and unchanged model/quantifier semantics. Anything automatic
//!    reasoning cannot prove compatible returns `NeedsReview` (NEVER silent pass).
//! 5. **Local Verdict Preservation**: Release reconciliation failure NEVER corrupts or hides the
//!    candidate's local verification verdict (e.g., `A` remains locally `Proved` even when release
//!    authorization is blocked because `B` is missing).

use crate::ProvedModule;
use crate::classify::FnSemanticProfile;
use crate::ledger::{ObligationStatus, ProofPolicy, ProveMetrics, ProveVerdict};
use crate::reuse::{ObservedProofGoal, ProofOrigin};
use crate::spec_ir::{ObligationSpecMeta, format_formal_expr};
use std::collections::{BTreeMap, BTreeSet};
use zil_base::{FileId, Fingerprint, FingerprintBuilder, ModuleId, SourceUnit, json_string};
use zil_syntax::formal::{
    FormalBinOp, FormalDecl, FormalExpr, FormalUnOp, parse_formal_item, parse_zilp_source,
};

/// Current schema version for serialized [`ReleaseBaseline`] manifests.
pub const RELEASE_BASELINE_SCHEMA_VERSION: u32 = 1;

/// Current binding canonicalization encoding version for serialized [`ReleaseBaseline`] manifests.
///
/// - Version `1` (legacy): pre-disjoint-namespace encoding (raw parameter names or `__zil_param_N`).
/// - Version `2` (legacy): capture-avoiding 3-namespace encoding (`__zil_fp_{i}` parameters,
///   `__zil_qb_{d}` De Bruijn local binders, `__zil_u_*` escaped reserved identifiers) + explicit
///   `target_visibility`, with coarse whole-module `spec.models` hashing in `model_domain_fp`.
/// - Version `3` (legacy): fine-grained per-obligation exact transitive semantic dependency closure
///   (ordinary functions, methods, `#model` functions, transitive callees, ADTs + `#inv`, foreign
///   declarations, dynamic dispatch targets, and protocols) in `model_domain_fp` / `contract_deps_fp`.
/// - Version `4`: unified context-aware `result` binding identity (lexical binders shadow implicit
///   return value `result`, `requires` and `old(...)` resolve `result` to positional `__zil_fp_{i}`),
///   spec-local `let`/`var` canonicalization in fingerprints & dependency closures, independent
///   public `#model` release contracts (`model::*`), and alpha-canonical model hashing.
pub const RELEASE_BINDING_ENCODING_VERSION: u32 = 4;

/// Visibility of the specification block owning a required release obligation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockVisibility {
    Public,
    Private,
}

impl BlockVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "public" | "Public" => Some(Self::Public),
            "private" | "Private" => Some(Self::Private),
            _ => None,
        }
    }
}

/// Parses a CLI/JSON string into [`ProofPolicy`].
pub fn parse_proof_policy(s: &str) -> Option<ProofPolicy> {
    match s {
        "auto" | "Auto" => Some(ProofPolicy::Auto),
        "bounded" | "Bounded" => Some(ProofPolicy::Bounded),
        "smt" | "Smt" => Some(ProofPolicy::Smt),
        "lean" | "Lean" => Some(ProofPolicy::Lean),
        "strict-hybrid" | "strict_hybrid" | "StrictHybrid" => Some(ProofPolicy::StrictHybrid),
        "strict-lean" | "strict_lean" | "StrictLean" => Some(ProofPolicy::StrictLean),
        _ => None,
    }
}

/// Monotonic strength rank for comparing [`ProofPolicy`] levels.
pub const fn policy_strength_rank(policy: ProofPolicy) -> u8 {
    match policy {
        ProofPolicy::Bounded => 1,
        ProofPolicy::Auto | ProofPolicy::Smt => 2,
        ProofPolicy::StrictHybrid => 3,
        ProofPolicy::Lean => 4,
        ProofPolicy::StrictLean => 5,
    }
}

/// Derives the honest achieved [`ProofPolicy`] from a discharged [`ObligationStatus`].
pub const fn achieved_policy_from_status(status: ObligationStatus) -> Option<ProofPolicy> {
    match status {
        ObligationStatus::ProvedLeanExternal => Some(ProofPolicy::StrictLean),
        ObligationStatus::ProvedKernel | ObligationStatus::ProvedAlethe => {
            Some(ProofPolicy::StrictHybrid)
        }
        ObligationStatus::ProvedSmtTrusted => Some(ProofPolicy::Smt),
        ObligationStatus::BoundedOnly => Some(ProofPolicy::Bounded),
        ObligationStatus::TrustedAxiom
        | ObligationStatus::Truncated
        | ObligationStatus::Unknown
        | ObligationStatus::Unsupported
        | ObligationStatus::Unproved
        | ObligationStatus::Failed => None,
    }
}

/// Returns `true` iff `(achieved, status)` is at least as strong as `required`.
pub const fn evidence_satisfies_policy(
    required: ProofPolicy,
    achieved: ProofPolicy,
    status: ObligationStatus,
) -> bool {
    let status_ok = match required {
        ProofPolicy::Bounded => matches!(
            status,
            ObligationStatus::BoundedOnly
                | ObligationStatus::ProvedSmtTrusted
                | ObligationStatus::ProvedKernel
                | ObligationStatus::ProvedAlethe
                | ObligationStatus::ProvedLeanExternal
        ),
        ProofPolicy::Auto | ProofPolicy::Smt => matches!(
            status,
            ObligationStatus::ProvedSmtTrusted
                | ObligationStatus::ProvedKernel
                | ObligationStatus::ProvedAlethe
                | ObligationStatus::ProvedLeanExternal
        ),
        ProofPolicy::StrictHybrid => matches!(
            status,
            ObligationStatus::ProvedKernel
                | ObligationStatus::ProvedAlethe
                | ObligationStatus::ProvedLeanExternal
        ),
        ProofPolicy::Lean | ProofPolicy::StrictLean => {
            matches!(status, ObligationStatus::ProvedLeanExternal)
        }
    };
    status_ok && policy_strength_rank(achieved) >= policy_strength_rank(required)
}

/// Canonical summary of a public specification commitment for §7.3 compatibility checking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicContractSummary {
    pub target: String,
    pub target_visibility: BlockVisibility,
    pub signature_fp: String,
    pub requires_clauses: Vec<String>,
    pub ensures_clauses: Vec<String>,
    pub env_requires: BTreeSet<String>,
    pub writes: BTreeSet<String>,
    pub exits: BTreeSet<String>,
    pub min_policy: ProofPolicy,
    pub assumptions: BTreeSet<String>,
    pub model_domain_fp: String,
    pub quantifier_shape_fp: String,
}

impl PublicContractSummary {
    pub fn to_json(&self) -> String {
        format!(
            concat!(
                "{{\"target\":{},\"target_visibility\":{},\"signature_fp\":{},\"requires_clauses\":[{}],",
                "\"ensures_clauses\":[{}],\"env_requires\":[{}],\"writes\":[{}],",
                "\"exits\":[{}],\"min_policy\":{},\"assumptions\":[{}],",
                "\"model_domain_fp\":{},\"quantifier_shape_fp\":{}}}"
            ),
            json_string(&self.target),
            json_string(self.target_visibility.as_str()),
            json_string(&self.signature_fp),
            json_str_list(&self.requires_clauses),
            json_str_list(&self.ensures_clauses),
            json_str_set(&self.env_requires),
            json_str_set(&self.writes),
            json_str_set(&self.exits),
            json_string(self.min_policy.as_str()),
            json_str_set(&self.assumptions),
            json_string(&self.model_domain_fp),
            json_string(&self.quantifier_shape_fp),
        )
    }

    fn to_json_v1(&self) -> String {
        format!(
            concat!(
                "{{\"target\":{},\"signature_fp\":{},\"requires_clauses\":[{}],",
                "\"ensures_clauses\":[{}],\"env_requires\":[{}],\"writes\":[{}],",
                "\"exits\":[{}],\"min_policy\":{},\"assumptions\":[{}],",
                "\"model_domain_fp\":{},\"quantifier_shape_fp\":{}}}"
            ),
            json_string(&self.target),
            json_string(&self.signature_fp),
            json_str_list(&self.requires_clauses),
            json_str_list(&self.ensures_clauses),
            json_str_set(&self.env_requires),
            json_str_set(&self.writes),
            json_str_set(&self.exits),
            json_string(self.min_policy.as_str()),
            json_str_set(&self.assumptions),
            json_string(&self.model_domain_fp),
            json_string(&self.quantifier_shape_fp),
        )
    }

    fn from_json_value(v: &JsonValue) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| "public_contract must be a JSON object".to_owned())?;
        let target = req_str(obj, "target")?;
        let target_visibility = match opt_str(obj, "target_visibility")? {
            Some(s) => BlockVisibility::parse(&s)
                .ok_or_else(|| format!("unknown target_visibility `{s}` in public_contract"))?,
            None => BlockVisibility::Private,
        };
        let signature_fp = req_str(obj, "signature_fp")?;
        let requires_clauses = opt_str_vec(obj, "requires_clauses")?;
        let ensures_clauses = opt_str_vec(obj, "ensures_clauses")?;
        let env_requires = opt_str_set(obj, "env_requires")?;
        let writes = opt_str_set(obj, "writes")?;
        let exits = opt_str_set(obj, "exits")?;
        let policy_str = req_str(obj, "min_policy")?;
        let min_policy = parse_proof_policy(&policy_str)
            .ok_or_else(|| format!("unknown min_policy `{policy_str}` in public_contract"))?;
        let assumptions = opt_str_set(obj, "assumptions")?;
        let model_domain_fp = opt_str(obj, "model_domain_fp")?.unwrap_or_default();
        let quantifier_shape_fp = opt_str(obj, "quantifier_shape_fp")?.unwrap_or_default();
        Ok(Self {
            target,
            target_visibility,
            signature_fp,
            requires_clauses,
            ensures_clauses,
            env_requires,
            writes,
            exits,
            min_policy,
            assumptions,
            model_domain_fp,
            quantifier_shape_fp,
        })
    }
}

/// Outcome of checking public contract compatibility (§7.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompatVerdict {
    Compatible { reason: String },
    NeedsReview { reasons: Vec<String> },
    Incompatible { reasons: Vec<String> },
}

/// Justification pair attached to candidate evidence when a public contract evolved.
///
/// [`reconcile_release_set`] ALWAYS re-evaluates [`check_public_compatibility`] live on
/// `(old_contract, new_contract)` and NEVER trusts a pre-computed verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatJustification {
    pub old_contract: PublicContractSummary,
    pub new_contract: PublicContractSummary,
}

/// One required obligation entry in the independently reviewed release baseline `B`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequiredObligation {
    pub id: String,
    pub target: String,
    pub block_visibility: BlockVisibility,
    pub target_visibility: BlockVisibility,
    pub proposition_fp: String,
    pub precondition_fp: String,
    pub target_pointer_width: u32,
    pub min_policy: ProofPolicy,
    pub allowed_assumptions: BTreeSet<String>,
    pub require_non_vacuous: bool,
    pub contract_deps_fp: Option<String>,
    pub public_contract: Option<PublicContractSummary>,
}

impl RequiredObligation {
    fn feed_hash(&self, b: &mut FingerprintBuilder, binding_encoding_version: u32) {
        fp_str(b, &self.id);
        fp_str(b, &self.target);
        fp_str(b, self.block_visibility.as_str());
        if binding_encoding_version >= 2 {
            fp_str(b, self.target_visibility.as_str());
        }
        fp_str(b, &self.proposition_fp);
        fp_str(b, &self.precondition_fp);
        b.update(&self.target_pointer_width.to_le_bytes());
        fp_str(b, self.min_policy.as_str());
        b.update(&(self.allowed_assumptions.len() as u64).to_le_bytes());
        for a in &self.allowed_assumptions {
            fp_str(b, a);
        }
        b.update(&[u8::from(self.require_non_vacuous)]);
        if binding_encoding_version >= 3 {
            match &self.contract_deps_fp {
                Some(fp) => {
                    b.update(&[1]);
                    fp_str(b, fp);
                }
                None => b.update(&[0]),
            }
        }
        match &self.public_contract {
            Some(pc) => {
                b.update(&[1]);
                if binding_encoding_version >= 2 {
                    fp_str(b, &pc.to_json());
                } else {
                    fp_str(b, &pc.to_json_v1());
                }
            }
            None => b.update(&[0]),
        }
    }

    pub fn to_json(&self) -> String {
        let deps_json = match &self.contract_deps_fp {
            Some(fp) => json_string(fp),
            None => "null".to_owned(),
        };
        let pc_json = match &self.public_contract {
            Some(pc) => pc.to_json(),
            None => "null".to_owned(),
        };
        format!(
            concat!(
                "{{\"id\":{},\"target\":{},\"block_visibility\":{},\"target_visibility\":{},\"proposition_fp\":{},",
                "\"precondition_fp\":{},\"target_pointer_width\":{},\"min_policy\":{},",
                "\"allowed_assumptions\":[{}],\"require_non_vacuous\":{},\"contract_deps_fp\":{},\"public_contract\":{}}}"
            ),
            json_string(&self.id),
            json_string(&self.target),
            json_string(self.block_visibility.as_str()),
            json_string(self.target_visibility.as_str()),
            json_string(&self.proposition_fp),
            json_string(&self.precondition_fp),
            self.target_pointer_width,
            json_string(self.min_policy.as_str()),
            json_str_set(&self.allowed_assumptions),
            self.require_non_vacuous,
            deps_json,
            pc_json,
        )
    }

    fn from_json_value(v: &JsonValue) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| "required_obligation must be a JSON object".to_owned())?;
        let id = req_str(obj, "id")?;
        let target = req_str(obj, "target")?;
        let vis_str = opt_str(obj, "block_visibility")?.unwrap_or_else(|| "public".to_owned());
        let block_visibility = BlockVisibility::parse(&vis_str)
            .ok_or_else(|| format!("unknown block_visibility `{vis_str}`"))?;
        let target_visibility = match opt_str(obj, "target_visibility")? {
            Some(s) => BlockVisibility::parse(&s)
                .ok_or_else(|| format!("unknown target_visibility `{s}`"))?,
            None => BlockVisibility::Private,
        };
        let proposition_fp = req_str(obj, "proposition_fp")?;
        let precondition_fp = opt_str(obj, "precondition_fp")?.unwrap_or_default();
        let pw_u64 = req_u64(obj, "target_pointer_width")?;
        let target_pointer_width = u32::try_from(pw_u64)
            .map_err(|_| "target_pointer_width out of u32 range".to_owned())?;
        let policy_str = req_str(obj, "min_policy")?;
        let min_policy = parse_proof_policy(&policy_str)
            .ok_or_else(|| format!("unknown min_policy `{policy_str}`"))?;
        let allowed_assumptions = opt_str_set(obj, "allowed_assumptions")?;
        let require_non_vacuous = opt_bool(obj, "require_non_vacuous")?.unwrap_or(true);
        let contract_deps_fp = opt_str(obj, "contract_deps_fp")?;
        let public_contract = match obj.get("public_contract") {
            None | Some(JsonValue::Null) => None,
            Some(other) => Some(PublicContractSummary::from_json_value(other)?),
        };
        Ok(Self {
            id,
            target,
            block_visibility,
            target_visibility,
            proposition_fp,
            precondition_fp,
            target_pointer_width,
            min_policy,
            allowed_assumptions,
            require_non_vacuous,
            contract_deps_fp,
            public_contract,
        })
    }
}

/// Independently reviewed immutable release baseline manifest representing required set `B`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseBaseline {
    pub schema_version: u32,
    pub binding_encoding_version: u32,
    pub baseline_id: String,
    pub baseline_sha256: Option<String>,
    pub required_obligations: Vec<RequiredObligation>,
}

impl ReleaseBaseline {
    /// Current binding canonicalization encoding version produced by this verifier.
    pub const CURRENT_BINDING_ENCODING_VERSION: u32 = RELEASE_BINDING_ENCODING_VERSION;

    /// Computes the canonical SHA-256 fingerprint of this baseline's required payload.
    ///
    /// Preserves exact v1 hash compatibility when `binding_encoding_version < 2` so legacy v1
    /// JSON baselines verify integrity cleanly before triggering an explicit `NeedsReview`
    /// migration diagnostic in [`reconcile_release_set`].
    pub fn canonical_payload_sha256(&self) -> String {
        let mut b = FingerprintBuilder::new();
        fp_str(&mut b, "zil.prove.release_baseline.v1");
        b.update(&self.schema_version.to_le_bytes());
        if self.binding_encoding_version >= 2 {
            b.update(&self.binding_encoding_version.to_le_bytes());
        }
        fp_str(&mut b, &self.baseline_id);
        b.update(&(self.required_obligations.len() as u64).to_le_bytes());
        for req in &self.required_obligations {
            req.feed_hash(&mut b, self.binding_encoding_version);
        }
        b.digest().to_hex()
    }

    /// Returns a copy of this baseline with `baseline_sha256` populated from its canonical hash.
    pub fn with_integrity_hash(mut self) -> Self {
        self.baseline_sha256 = Some(self.canonical_payload_sha256());
        self
    }

    /// Verifies `schema_version` and optional `baseline_sha256` integrity hash.
    pub fn verify_integrity(&self) -> Result<(), ReleaseViolationKind> {
        if self.schema_version != RELEASE_BASELINE_SCHEMA_VERSION {
            return Err(ReleaseViolationKind::BaselineTampered {
                reason: format!(
                    "unsupported baseline schema_version {} (expected {})",
                    self.schema_version, RELEASE_BASELINE_SCHEMA_VERSION
                ),
            });
        }
        if let Some(expected) = &self.baseline_sha256 {
            let actual = self.canonical_payload_sha256();
            if expected != &actual {
                return Err(ReleaseViolationKind::BaselineIntegrityFailed {
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Serializes this baseline to deterministic JSON.
    pub fn to_json(&self) -> String {
        let sha_json = match &self.baseline_sha256 {
            Some(s) => json_string(s),
            None => "null".to_owned(),
        };
        let reqs: Vec<String> = self
            .required_obligations
            .iter()
            .map(RequiredObligation::to_json)
            .collect();
        format!(
            "{{\"schema_version\":{},\"binding_encoding_version\":{},\"baseline_id\":{},\"baseline_sha256\":{},\"required_obligations\":[{}]}}",
            self.schema_version,
            self.binding_encoding_version,
            json_string(&self.baseline_id),
            sha_json,
            reqs.join(",")
        )
    }

    /// Parses a [`ReleaseBaseline`] from JSON text.
    ///
    /// Older v1 JSON files that omit `binding_encoding_version` default to `1` so
    /// [`reconcile_release_set`] emits a clean `NeedsReview` migration diagnostic rather than
    /// misleading contract-diff failures.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let value = parse_json(raw)?;
        let obj = value
            .as_object()
            .ok_or_else(|| "release baseline root must be a JSON object".to_owned())?;
        let sv_u64 = req_u64(obj, "schema_version")?;
        let schema_version =
            u32::try_from(sv_u64).map_err(|_| "schema_version out of u32 range".to_owned())?;
        if schema_version != RELEASE_BASELINE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported release baseline schema_version {schema_version} (expected {RELEASE_BASELINE_SCHEMA_VERSION})"
            ));
        }
        let binding_encoding_version = match obj.get("binding_encoding_version") {
            None | Some(JsonValue::Null) => 1u32,
            Some(v) => {
                let u = v.as_u64().ok_or_else(|| {
                    "field `binding_encoding_version` must be a non-negative integer".to_owned()
                })?;
                u32::try_from(u)
                    .map_err(|_| "binding_encoding_version out of u32 range".to_owned())?
            }
        };
        let baseline_id = req_str(obj, "baseline_id")?;
        let baseline_sha256 = opt_str(obj, "baseline_sha256")?;
        let req_arr = obj
            .get("required_obligations")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| "missing or non-array `required_obligations`".to_owned())?;
        let mut required_obligations = Vec::with_capacity(req_arr.len());
        for item in req_arr {
            required_obligations.push(RequiredObligation::from_json_value(item)?);
        }
        Ok(Self {
            schema_version,
            binding_encoding_version,
            baseline_id,
            baseline_sha256,
            required_obligations,
        })
    }

    /// Constructs a [`ReleaseBaseline`] snapshot from a cleanly verified [`ProvedModule`].
    ///
    /// Captures authoritative root obligations (from `proved.obligation_meta` plus `unsafe::*`
    /// obligations) with their REAL `block_visibility`, REAL `target_visibility`, REAL
    /// `proposition_fp`, REAL `precondition_fp`, and populated `public_contract` (never hardcoding
    /// `Public` or leaving `public_contract` empty).
    pub fn from_proved_module(
        proved: &ProvedModule,
        baseline_id: impl Into<String>,
        target_pointer_width: u32,
        min_policy: ProofPolicy,
    ) -> Self {
        let view = CandidateReleaseView::from_proved_module(proved, target_pointer_width);
        let has_meta = !proved.obligation_meta.is_empty();
        let required_obligations = view
            .entries
            .into_iter()
            .filter(|e| {
                if e.id.starts_with("model::") {
                    e.block_visibility == BlockVisibility::Public
                        || e.target_visibility == BlockVisibility::Public
                } else {
                    !has_meta
                        || proved.obligation_meta.contains_key(&e.id)
                        || e.id.starts_with("unsafe::")
                }
            })
            .map(|e| {
                let mut public_contract = e.public_contract;
                if let Some(ref mut pc) = public_contract {
                    pc.min_policy = min_policy;
                }
                RequiredObligation {
                    id: e.id,
                    target: e.target,
                    block_visibility: e.block_visibility,
                    target_visibility: e.target_visibility,
                    proposition_fp: e.proposition_fp,
                    precondition_fp: e.precondition_fp,
                    target_pointer_width,
                    min_policy,
                    allowed_assumptions: e.used_assumptions,
                    require_non_vacuous: true,
                    contract_deps_fp: e.contract_deps_fp,
                    public_contract,
                }
            })
            .collect();
        Self {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: baseline_id.into(),
            baseline_sha256: None,
            required_obligations,
        }
        .with_integrity_hash()
    }
}

/// One candidate evidence entry in `C`, derived from freshly verified or fully replayed proof output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateEvidence {
    pub id: String,
    pub target: String,
    pub block_visibility: BlockVisibility,
    pub target_visibility: BlockVisibility,
    pub proposition_fp: String,
    pub precondition_fp: String,
    pub target_pointer_width: u32,
    pub achieved_policy: ProofPolicy,
    pub used_assumptions: BTreeSet<String>,
    pub freshly_verified_or_replayed: bool,
    pub dependency_closure_valid: bool,
    pub vacuity_checked: bool,
    pub status: ObligationStatus,
    pub has_proof_evidence: bool,
    pub contract_deps_fp: Option<String>,
    pub public_contract: Option<PublicContractSummary>,
    pub compat_proof: Option<CompatJustification>,
}

/// Complete candidate evidence view `C` built from a [`ProvedModule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateReleaseView {
    pub module_name: String,
    pub local_verdict: ProveVerdict,
    pub entries: Vec<CandidateEvidence>,
}

fn build_public_contract(
    meta: &ObligationSpecMeta,
    policy: ProofPolicy,
    assumptions: &BTreeSet<String>,
) -> Option<PublicContractSummary> {
    if !meta.supports_auto_compat {
        return None;
    }
    let target_visibility = match meta.target_is_public {
        Some(true) => BlockVisibility::Public,
        _ => BlockVisibility::Private,
    };
    let requires_clauses: Vec<String> = meta.requires.iter().map(format_formal_expr).collect();
    let ensures_clauses: Vec<String> = meta.ensures.iter().map(format_formal_expr).collect();
    let env_requires: BTreeSet<String> = meta
        .stables
        .iter()
        .map(|s| format!("stable {}", format_formal_expr(s)))
        .collect();
    let writes: BTreeSet<String> = meta.modifies.iter().map(format_formal_expr).collect();
    let mut exits = BTreeSet::new();
    if !meta.has_no_trap {
        exits.insert("may_trap".to_owned());
    }
    Some(PublicContractSummary {
        target: meta.target.clone(),
        target_visibility,
        signature_fp: meta.signature_fp.clone(),
        requires_clauses,
        ensures_clauses,
        env_requires,
        writes,
        exits,
        min_policy: policy,
        assumptions: assumptions.clone(),
        model_domain_fp: meta.model_domain_fp.clone(),
        quantifier_shape_fp: meta.quantifier_shape_fp.clone(),
    })
}

fn lookup_profile<'a>(
    exact: &BTreeMap<&'a str, &'a FnSemanticProfile>,
    short_counts: &BTreeMap<&'a str, usize>,
    short: &BTreeMap<&'a str, &'a FnSemanticProfile>,
    target: &str,
) -> Option<&'a FnSemanticProfile> {
    exact.get(target).copied().or_else(|| {
        if short_counts.get(target) == Some(&1) {
            short.get(target).copied()
        } else {
            None
        }
    })
}

impl CandidateReleaseView {
    /// Builds a [`CandidateReleaseView`] strictly from a freshly verified or fully replayed
    /// [`ProvedModule`], never trusting raw cache hit counts, bare obligation names, or
    /// unbacked status enums alone.
    pub fn from_proved_module(proved: &ProvedModule, target_pointer_width: u32) -> Self {
        let ledger = &proved.trust_ledger;
        let local_verdict = proved.policy_verdict();
        let ledger_fresh = !ledger.stale && !ledger.cancelled;

        // Index observed goals by obligation_kind for freshness/origin and child VC linkage.
        let mut contract_fp_by_ob: BTreeMap<String, String> = BTreeMap::new();
        let mut goal_origin_by_ob: BTreeMap<String, ProofOrigin> = BTreeMap::new();
        let mut observed_by_kind: BTreeMap<&str, Vec<&ObservedProofGoal>> = BTreeMap::new();
        for g in &proved.observed_goals {
            let fp_hex = g.contract_fp.to_hex();
            contract_fp_by_ob
                .entry(g.goal_key.obligation_kind.clone())
                .or_insert(fp_hex);
            goal_origin_by_ob
                .entry(g.goal_key.obligation_kind.clone())
                .and_modify(|prev| {
                    if g.origin == ProofOrigin::Uncovered {
                        *prev = ProofOrigin::Uncovered;
                    }
                })
                .or_insert(g.origin);
            observed_by_kind
                .entry(g.goal_key.obligation_kind.as_str())
                .or_default()
                .push(g);
        }

        // Index real ProofRecord entries from TrustLedger (never trust status enum alone!).
        let mut direct_strict_records: BTreeSet<&str> = BTreeSet::new();
        let mut direct_lean_records: BTreeSet<&str> = BTreeSet::new();
        let mut direct_any_records: BTreeSet<&str> = BTreeSet::new();
        let mut vacuity_by_ob: BTreeMap<&str, bool> = BTreeMap::new();

        for rec in &ledger.kernel_checked_lemmas {
            direct_strict_records.insert(rec.obligation.as_str());
            direct_any_records.insert(rec.obligation.as_str());
            vacuity_by_ob
                .entry(rec.obligation.as_str())
                .and_modify(|v| *v = *v && rec.vacuity_checked)
                .or_insert(rec.vacuity_checked);
        }
        for rec in &ledger.smt_checked_proofs {
            if rec.proof_object_checked {
                direct_strict_records.insert(rec.obligation.as_str());
            }
            direct_any_records.insert(rec.obligation.as_str());
            vacuity_by_ob
                .entry(rec.obligation.as_str())
                .and_modify(|v| *v = *v && rec.vacuity_checked)
                .or_insert(rec.vacuity_checked);
        }
        for rec in &ledger.lean_checked_theorems {
            if rec.proof_object_checked {
                direct_strict_records.insert(rec.obligation.as_str());
                direct_lean_records.insert(rec.obligation.as_str());
            }
            direct_any_records.insert(rec.obligation.as_str());
            vacuity_by_ob
                .entry(rec.obligation.as_str())
                .and_modify(|v| *v = *v && rec.vacuity_checked)
                .or_insert(rec.vacuity_checked);
        }
        for rec in ledger
            .smt_trusted_vcs
            .iter()
            .chain(ledger.bounded_checks.iter())
        {
            direct_any_records.insert(rec.obligation.as_str());
            vacuity_by_ob
                .entry(rec.obligation.as_str())
                .and_modify(|v| *v = *v && rec.vacuity_checked)
                .or_insert(rec.vacuity_checked);
        }

        // Map Lean root obligations (`spec_clause::...`, `lemma::...`) to `lean::<thm.name>`.
        let mut lean_root_to_ob: BTreeMap<&str, String> = BTreeMap::new();
        for thm in &proved.exported_lean {
            if !thm.root_obligation.is_empty() {
                lean_root_to_ob.insert(thm.root_obligation.as_str(), format!("lean::{}", thm.name));
            }
        }

        // Index semantic IR profiles for structural 0-risk-op verification checks.
        let mut profile_exact: BTreeMap<&str, &FnSemanticProfile> = BTreeMap::new();
        let mut profile_short_counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut profile_short: BTreeMap<&str, &FnSemanticProfile> = BTreeMap::new();
        for p in &proved.profiles {
            profile_exact.insert(p.name.as_str(), p);
            if let Some(short) = p.name.split(['.', ':']).next_back() {
                *profile_short_counts.entry(short).or_insert(0) += 1;
                profile_short.insert(short, p);
            }
        }

        let global_axioms: Vec<String> = ledger
            .axioms
            .iter()
            .map(|a| format!("axiom::{}", a.name))
            .collect();

        let mut entries = Vec::with_capacity(ledger.obligations.len());
        for ob in &ledger.obligations {
            let meta_opt = proved.obligation_meta.get(&ob.name);
            let target = meta_opt
                .map(|m| m.target.clone())
                .unwrap_or_else(|| extract_obligation_target(&ob.name));
            let block_visibility = match meta_opt {
                Some(m) if m.is_public => BlockVisibility::Public,
                _ => BlockVisibility::Private,
            };
            let target_visibility = match meta_opt.and_then(|m| m.target_is_public) {
                Some(true) => BlockVisibility::Public,
                _ => BlockVisibility::Private,
            };
            let proposition_fp = match meta_opt {
                Some(m) => m.proposition_fp.clone(),
                None => {
                    let mut b = FingerprintBuilder::new();
                    fp_str(&mut b, "zil.release.unbacked_prop.v1");
                    fp_str(&mut b, &ob.name);
                    if let Some(cfp) = contract_fp_by_ob.get(&ob.name) {
                        fp_str(&mut b, cfp);
                    } else {
                        fp_str(&mut b, &ob.phase);
                        fp_str(&mut b, &ob.detail);
                    }
                    b.digest().to_hex()
                }
            };
            let precondition_fp = match meta_opt {
                Some(m) => m.precondition_fp.clone(),
                None => {
                    let mut b = FingerprintBuilder::new();
                    fp_str(&mut b, "zil.release.unbacked_pre.v1");
                    fp_str(&mut b, &ob.name);
                    b.update(&(ob.block_id.unwrap_or(usize::MAX) as u64).to_le_bytes());
                    b.digest().to_hex()
                }
            };

            let mut used_assumptions = ob.used_assumptions.clone();
            for ax in &global_axioms {
                used_assumptions.insert(ax.clone());
            }
            for st in &ledger.stability_assumptions {
                if st.function == target || ob.name.contains(&st.function) {
                    used_assumptions.insert(format!("stable::{}", st.scope));
                }
            }
            if ob.status == ObligationStatus::TrustedAxiom
                || ob.name.starts_with("ffi_assumption::")
            {
                used_assumptions.insert(ob.name.clone());
            }

            let origin_uncovered = goal_origin_by_ob
                .get(&ob.name)
                .is_some_and(|o| *o == ProofOrigin::Uncovered);
            let achieved_policy =
                achieved_policy_from_status(ob.status).unwrap_or(ProofPolicy::Bounded);
            let status_discharged = achieved_policy_from_status(ob.status).is_some();
            let freshly_verified_or_replayed =
                ledger_fresh && status_discharged && !origin_uncovered;

            let target_prefix = format!("{target}::");
            let no_trap_prefix = format!("no_trap::{target}::");
            let profile = lookup_profile(
                &profile_exact,
                &profile_short_counts,
                &profile_short,
                &target,
            );
            let zero_trap_structural_ok = ob.phase == "no-trap-arith"
                && ob.detail.contains("all 0 checked arithmetic site(s)")
                && profile.is_some_and(|p| p.no_arith_trap && p.arith_trap_sites.is_empty());
            let no_cancel_edge_ok = ob.phase == "async-protocol"
                && ob.detail.contains("no cancel edge reachable")
                && profile.is_some_and(|p| !p.is_async_suspending);

            let has_proof_evidence = match ob.status {
                ObligationStatus::ProvedLeanExternal => {
                    direct_lean_records.contains(ob.name.as_str())
                        || lean_root_to_ob
                            .get(ob.name.as_str())
                            .is_some_and(|ln| direct_lean_records.contains(ln.as_str()))
                }
                ObligationStatus::ProvedKernel => direct_strict_records.contains(ob.name.as_str()),
                ObligationStatus::ProvedAlethe => {
                    direct_strict_records.contains(ob.name.as_str())
                        || observed_by_kind.get(ob.name.as_str()).is_some_and(|gs| {
                            gs.iter().any(|g| {
                                g.status == ObligationStatus::ProvedAlethe
                                    && g.origin != ProofOrigin::Uncovered
                                    && ledger.smt_checked_proofs.iter().any(|r| {
                                        r.proof_object_checked
                                            && (r.obligation == ob.name
                                                || r.obligation
                                                    .starts_with(&format!("{}::", g.owner_def))
                                                || r.obligation.starts_with(&target_prefix))
                                    })
                            })
                        })
                        || (ob.phase == "no-trap-arith"
                            && (ledger.smt_checked_proofs.iter().any(|r| {
                                r.proof_object_checked && r.obligation.starts_with(&no_trap_prefix)
                            }) || zero_trap_structural_ok))
                        || no_cancel_edge_ok
                }
                ObligationStatus::ProvedSmtTrusted => {
                    direct_any_records.contains(ob.name.as_str())
                        || observed_by_kind.get(ob.name.as_str()).is_some_and(|gs| {
                            gs.iter().any(|g| {
                                g.status.satisfies_unbounded(false)
                                    && g.origin != ProofOrigin::Uncovered
                                    && ledger
                                        .smt_trusted_vcs
                                        .iter()
                                        .chain(ledger.smt_checked_proofs.iter())
                                        .any(|r| {
                                            r.obligation == ob.name
                                                || r.obligation
                                                    .starts_with(&format!("{}::", g.owner_def))
                                                || r.obligation.starts_with(&target_prefix)
                                        })
                            })
                        })
                        || (ob.phase == "no-trap-arith"
                            && (ledger
                                .smt_trusted_vcs
                                .iter()
                                .chain(ledger.smt_checked_proofs.iter())
                                .any(|r| r.obligation.starts_with(&no_trap_prefix))
                                || zero_trap_structural_ok))
                        || no_cancel_edge_ok
                }
                ObligationStatus::BoundedOnly => {
                    direct_any_records.contains(ob.name.as_str())
                        || observed_by_kind.get(ob.name.as_str()).is_some_and(|gs| {
                            gs.iter().any(|g| {
                                g.status == ObligationStatus::BoundedOnly
                                    && g.origin != ProofOrigin::Uncovered
                            })
                        })
                        || zero_trap_structural_ok
                }
                _ => false,
            };

            let child_vacuity_failed = ledger
                .smt_checked_proofs
                .iter()
                .chain(ledger.smt_trusted_vcs.iter())
                .chain(ledger.kernel_checked_lemmas.iter())
                .chain(ledger.lean_checked_theorems.iter())
                .any(|r| {
                    !r.vacuity_checked
                        && (r.obligation == ob.name
                            || r.obligation.starts_with(&target_prefix)
                            || (ob.phase == "no-trap-arith"
                                && r.obligation.starts_with(&no_trap_prefix)))
                });
            let vacuity_checked = if child_vacuity_failed {
                false
            } else {
                vacuity_by_ob
                    .get(ob.name.as_str())
                    .copied()
                    .unwrap_or(status_discharged && ob.status != ObligationStatus::BoundedOnly)
            };

            let contract_deps_fp = meta_opt.map(|m| m.model_domain_fp.clone());
            let public_contract =
                meta_opt.and_then(|m| build_public_contract(m, achieved_policy, &used_assumptions));

            entries.push(CandidateEvidence {
                id: ob.name.clone(),
                target,
                block_visibility,
                target_visibility,
                proposition_fp,
                precondition_fp,
                target_pointer_width,
                achieved_policy,
                used_assumptions,
                freshly_verified_or_replayed,
                dependency_closure_valid: ledger_fresh,
                vacuity_checked,
                status: ob.status,
                has_proof_evidence,
                contract_deps_fp,
                public_contract,
                compat_proof: None,
            });
        }

        Self {
            module_name: proved.module_name.clone(),
            local_verdict,
            entries,
        }
    }
}

fn extract_obligation_target(name: &str) -> String {
    let parts: Vec<&str> = name.split("::").collect();
    match parts.as_slice() {
        ["model", "trait", trait_name, model_name] => format!("{trait_name}::{model_name}"),
        ["model", "impl", trait_name, target_type, model_name] => {
            format!("{trait_name}::{target_type}::{model_name}")
        }
        _ if parts.len() >= 2 => parts[1].to_owned(),
        _ => name.to_owned(),
    }
}

/// Machine-readable reason why release authorization (`B ⊆ C`) failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseViolationKind {
    EmptyRequiredSet,
    BaselineTampered {
        reason: String,
    },
    BaselineIntegrityFailed {
        expected: String,
        actual: String,
    },
    MissingRequired {
        id: String,
    },
    VisibilityReduced {
        id: String,
        required: BlockVisibility,
        actual: BlockVisibility,
    },
    TargetVisibilityReduced {
        id: String,
        target: String,
        required: BlockVisibility,
        actual: BlockVisibility,
    },
    ConfigMismatch {
        id: String,
        expected_pointer_width: u32,
        actual_pointer_width: u32,
    },
    StaleEvidence {
        id: String,
        reason: String,
    },
    EvidenceDowngraded {
        id: String,
        required: ProofPolicy,
        achieved: ProofPolicy,
        status: ObligationStatus,
    },
    MissingProofEvidence {
        id: String,
        status: ObligationStatus,
    },
    UnauthorizedAssumptions {
        id: String,
        unauthorized: BTreeSet<String>,
    },
    VacuityUnchecked {
        id: String,
    },
    NeedsReview {
        id: String,
        reasons: Vec<String>,
    },
    IncompatibleContract {
        id: String,
        reasons: Vec<String>,
    },
    StatusNotDischarged {
        id: String,
        status: ObligationStatus,
    },
}

impl ReleaseViolationKind {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::EmptyRequiredSet => "EmptyRequiredSet",
            Self::BaselineTampered { .. } => "BaselineTampered",
            Self::BaselineIntegrityFailed { .. } => "BaselineIntegrityFailed",
            Self::MissingRequired { .. } => "MissingRequired",
            Self::VisibilityReduced { .. } => "VisibilityReduced",
            Self::TargetVisibilityReduced { .. } => "TargetVisibilityReduced",
            Self::ConfigMismatch { .. } => "ConfigMismatch",
            Self::StaleEvidence { .. } => "StaleEvidence",
            Self::EvidenceDowngraded { .. } => "EvidenceDowngraded",
            Self::MissingProofEvidence { .. } => "MissingProofEvidence",
            Self::UnauthorizedAssumptions { .. } => "UnauthorizedAssumptions",
            Self::VacuityUnchecked { .. } => "VacuityUnchecked",
            Self::NeedsReview { .. } => "NeedsReview",
            Self::IncompatibleContract { .. } => "IncompatibleContract",
            Self::StatusNotDischarged { .. } => "StatusNotDischarged",
        }
    }

    pub fn to_json(&self) -> String {
        match self {
            Self::EmptyRequiredSet => {
                "{\"kind\":\"EmptyRequiredSet\",\"detail\":\"release baseline required set B is empty\"}"
                    .to_owned()
            }
            Self::BaselineTampered { reason } => format!(
                "{{\"kind\":\"BaselineTampered\",\"reason\":{}}}",
                json_string(reason)
            ),
            Self::BaselineIntegrityFailed { expected, actual } => format!(
                "{{\"kind\":\"BaselineIntegrityFailed\",\"expected\":{},\"actual\":{}}}",
                json_string(expected),
                json_string(actual)
            ),
            Self::MissingRequired { id } => format!(
                "{{\"kind\":\"MissingRequired\",\"id\":{}}}",
                json_string(id)
            ),
            Self::VisibilityReduced {
                id,
                required,
                actual,
            } => format!(
                "{{\"kind\":\"VisibilityReduced\",\"id\":{},\"required\":{},\"actual\":{}}}",
                json_string(id),
                json_string(required.as_str()),
                json_string(actual.as_str())
            ),
            Self::TargetVisibilityReduced {
                id,
                target,
                required,
                actual,
            } => format!(
                "{{\"kind\":\"TargetVisibilityReduced\",\"id\":{},\"target\":{},\"required\":{},\"actual\":{}}}",
                json_string(id),
                json_string(target),
                json_string(required.as_str()),
                json_string(actual.as_str())
            ),
            Self::ConfigMismatch {
                id,
                expected_pointer_width,
                actual_pointer_width,
            } => format!(
                "{{\"kind\":\"ConfigMismatch\",\"id\":{},\"expected_pointer_width\":{},\"actual_pointer_width\":{}}}",
                json_string(id),
                expected_pointer_width,
                actual_pointer_width
            ),
            Self::StaleEvidence { id, reason } => format!(
                "{{\"kind\":\"StaleEvidence\",\"id\":{},\"reason\":{}}}",
                json_string(id),
                json_string(reason)
            ),
            Self::EvidenceDowngraded {
                id,
                required,
                achieved,
                status,
            } => format!(
                "{{\"kind\":\"EvidenceDowngraded\",\"id\":{},\"required\":{},\"achieved\":{},\"status\":{}}}",
                json_string(id),
                json_string(required.as_str()),
                json_string(achieved.as_str()),
                json_string(status.as_str())
            ),
            Self::MissingProofEvidence { id, status } => format!(
                "{{\"kind\":\"MissingProofEvidence\",\"id\":{},\"status\":{}}}",
                json_string(id),
                json_string(status.as_str())
            ),
            Self::UnauthorizedAssumptions { id, unauthorized } => format!(
                "{{\"kind\":\"UnauthorizedAssumptions\",\"id\":{},\"unauthorized\":[{}]}}",
                json_string(id),
                json_str_set(unauthorized)
            ),
            Self::VacuityUnchecked { id } => format!(
                "{{\"kind\":\"VacuityUnchecked\",\"id\":{}}}",
                json_string(id)
            ),
            Self::NeedsReview { id, reasons } => format!(
                "{{\"kind\":\"NeedsReview\",\"id\":{},\"reasons\":[{}]}}",
                json_string(id),
                json_str_list(reasons)
            ),
            Self::IncompatibleContract { id, reasons } => format!(
                "{{\"kind\":\"IncompatibleContract\",\"id\":{},\"reasons\":[{}]}}",
                json_string(id),
                json_str_list(reasons)
            ),
            Self::StatusNotDischarged { id, status } => format!(
                "{{\"kind\":\"StatusNotDischarged\",\"id\":{},\"status\":{}}}",
                json_string(id),
                json_string(status.as_str())
            ),
        }
    }
}

/// Complete audit report of release required-set reconciliation `B ⊆ C`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseReconciliation {
    pub authorized: bool,
    /// Candidate's local verdict preserved unchanged even when release authorization is blocked.
    pub local_verdict: ProveVerdict,
    pub baseline_id: String,
    pub baseline_source_path: Option<String>,
    pub baseline_sha256: Option<String>,
    pub required_count: usize,
    pub satisfied_ids: Vec<String>,
    pub violations: Vec<ReleaseViolationKind>,
}

impl ReleaseReconciliation {
    pub fn to_json(&self) -> String {
        let viols: Vec<String> = self
            .violations
            .iter()
            .map(ReleaseViolationKind::to_json)
            .collect();
        let src_path_json = match &self.baseline_source_path {
            Some(p) => json_string(p),
            None => "null".to_owned(),
        };
        let sha_json = match &self.baseline_sha256 {
            Some(s) => json_string(s),
            None => "null".to_owned(),
        };
        format!(
            concat!(
                "{{\"authorized\":{},\"local_verdict\":{},\"baseline_id\":{},",
                "\"baseline_source_path\":{},\"baseline_sha256\":{},",
                "\"required_count\":{},\"satisfied_ids\":[{}],\"violations\":[{}]}}"
            ),
            self.authorized,
            json_string(self.local_verdict.as_str()),
            json_string(&self.baseline_id),
            src_path_json,
            sha_json,
            self.required_count,
            json_str_list(&self.satisfied_ids),
            viols.join(","),
        )
    }
}

/// Verifies that a candidate branch has NOT mutated, deleted obligations from, or relaxed
/// policies in the independently reviewed immutable release baseline.
pub fn verify_baseline_unchanged(
    reviewed_baseline_bytes: &[u8],
    candidate_baseline_bytes: &[u8],
) -> Result<(), ReleaseViolationKind> {
    let reviewed_sha = Fingerprint::of(reviewed_baseline_bytes).to_hex();
    let candidate_sha = Fingerprint::of(candidate_baseline_bytes).to_hex();
    if reviewed_sha == candidate_sha && reviewed_baseline_bytes == candidate_baseline_bytes {
        return Ok(());
    }

    // Attempt semantic diff to produce an actionable audit reason.
    let reviewed_str = std::str::from_utf8(reviewed_baseline_bytes).ok();
    let candidate_str = std::str::from_utf8(candidate_baseline_bytes).ok();
    if let (Some(r_str), Some(c_str)) = (reviewed_str, candidate_str)
        && let (Ok(reviewed), Ok(candidate)) = (
            ReleaseBaseline::from_json(r_str),
            ReleaseBaseline::from_json(c_str),
        )
    {
        let mut details = Vec::new();
        if candidate.binding_encoding_version != reviewed.binding_encoding_version {
            details.push(format!(
                "changed binding_encoding_version from {} to {}",
                reviewed.binding_encoding_version, candidate.binding_encoding_version
            ));
        }
        let cand_by_id: BTreeMap<&str, &RequiredObligation> = candidate
            .required_obligations
            .iter()
            .map(|r| (r.id.as_str(), r))
            .collect();
        for req in &reviewed.required_obligations {
            match cand_by_id.get(req.id.as_str()) {
                None => details.push(format!("deleted required obligation `{}`", req.id)),
                Some(c_req) => {
                    if policy_strength_rank(c_req.min_policy) < policy_strength_rank(req.min_policy)
                    {
                        details.push(format!(
                            "relaxed min_policy for `{}` from `{}` to `{}`",
                            req.id,
                            req.min_policy.as_str(),
                            c_req.min_policy.as_str()
                        ));
                    }
                    if c_req.target_pointer_width != req.target_pointer_width {
                        details.push(format!(
                            "changed target_pointer_width for `{}` from {} to {}",
                            req.id, req.target_pointer_width, c_req.target_pointer_width
                        ));
                    }
                    if c_req.proposition_fp != req.proposition_fp {
                        details.push(format!("altered proposition_fp for `{}`", req.id));
                    }
                    if c_req.precondition_fp != req.precondition_fp {
                        details.push(format!("altered precondition_fp for `{}`", req.id));
                    }
                    if req.block_visibility == BlockVisibility::Public
                        && c_req.block_visibility != BlockVisibility::Public
                    {
                        details.push(format!(
                            "downgraded block_visibility for `{}` from `public` to `{}`",
                            req.id,
                            c_req.block_visibility.as_str()
                        ));
                    }
                    if req.target_visibility == BlockVisibility::Public
                        && c_req.target_visibility != BlockVisibility::Public
                    {
                        details.push(format!(
                            "downgraded target_visibility for `{}` from `public` to `{}`",
                            req.id,
                            c_req.target_visibility.as_str()
                        ));
                    }
                    if !c_req
                        .allowed_assumptions
                        .is_subset(&req.allowed_assumptions)
                    {
                        details.push(format!("expanded allowed_assumptions for `{}`", req.id));
                    }
                    if req.require_non_vacuous && !c_req.require_non_vacuous {
                        details.push(format!("disabled require_non_vacuous for `{}`", req.id));
                    }
                    if c_req.contract_deps_fp != req.contract_deps_fp {
                        details.push(format!("altered contract_deps_fp for `{}`", req.id));
                    }
                    match (&req.public_contract, &c_req.public_contract) {
                        (Some(r_pc), Some(c_pc)) => {
                            if c_pc.signature_fp != r_pc.signature_fp {
                                details.push(format!(
                                    "altered public_contract.signature_fp for `{}`",
                                    req.id
                                ));
                            } else if r_pc.target_visibility == BlockVisibility::Public
                                && c_pc.target_visibility != BlockVisibility::Public
                            {
                                details.push(format!(
                                    "downgraded public_contract.target_visibility for `{}` from `public` to `{}`",
                                    req.id,
                                    c_pc.target_visibility.as_str()
                                ));
                            } else if c_pc != r_pc {
                                details.push(format!("altered public_contract for `{}`", req.id));
                            }
                        }
                        (Some(_), None) => {
                            details.push(format!("stripped public_contract for `{}`", req.id));
                        }
                        (None, Some(_)) => {
                            details.push(format!("altered public_contract for `{}`", req.id));
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        if !details.is_empty() {
            return Err(ReleaseViolationKind::BaselineTampered {
                reason: details.join("; "),
            });
        }
    }

    Err(ReleaseViolationKind::BaselineTampered {
        reason: format!(
            "candidate baseline bytes differ from reviewed immutable baseline (reviewed={reviewed_sha}, candidate={candidate_sha})"
        ),
    })
}

/// Reconciles candidate evidence `C` against an independently reviewed immutable baseline `B`
/// (`B ⊆ C`), optionally verifying that the candidate branch did not tamper with `B`.
pub fn reconcile_release_set_with_reviewed_baseline(
    reviewed_baseline_bytes: &[u8],
    candidate_baseline_bytes: Option<&[u8]>,
    candidate: &CandidateReleaseView,
    require_non_empty: bool,
) -> ReleaseReconciliation {
    let reviewed_sha = Fingerprint::of(reviewed_baseline_bytes).to_hex();
    let reviewed_str = match std::str::from_utf8(reviewed_baseline_bytes) {
        Ok(s) => s,
        Err(e) => {
            return ReleaseReconciliation {
                authorized: false,
                local_verdict: candidate.local_verdict,
                baseline_id: "<unreadable>".to_owned(),
                baseline_source_path: None,
                baseline_sha256: Some(reviewed_sha),
                required_count: 0,
                satisfied_ids: Vec::new(),
                violations: vec![ReleaseViolationKind::BaselineTampered {
                    reason: format!("reviewed baseline is not valid UTF-8: {e}"),
                }],
            };
        }
    };
    let baseline = match ReleaseBaseline::from_json(reviewed_str) {
        Ok(b) => b,
        Err(e) => {
            return ReleaseReconciliation {
                authorized: false,
                local_verdict: candidate.local_verdict,
                baseline_id: "<invalid>".to_owned(),
                baseline_source_path: None,
                baseline_sha256: Some(reviewed_sha),
                required_count: 0,
                satisfied_ids: Vec::new(),
                violations: vec![ReleaseViolationKind::BaselineTampered {
                    reason: format!("invalid reviewed baseline JSON: {e}"),
                }],
            };
        }
    };

    let mut rec = reconcile_release_set(&baseline, candidate, require_non_empty);
    rec.baseline_sha256 = Some(reviewed_sha);
    if let Some(cand_bytes) = candidate_baseline_bytes
        && let Err(v) = verify_baseline_unchanged(reviewed_baseline_bytes, cand_bytes)
    {
        rec.violations.insert(0, v);
        rec.authorized = false;
    }
    rec
}

fn parse_spec_clause_identity(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix("spec_clause::")?;
    let parts: Vec<&str> = rest.split("::").collect();
    let (target, suffix) = match parts.as_slice() {
        [target, suffix] => (*target, *suffix),
        [target, blk, suffix]
            if blk
                .strip_prefix('b')
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) =>
        {
            (*target, *suffix)
        }
        _ => return None,
    };
    let kind = if suffix.starts_with("ensures_cancel_") {
        "ensures_cancel"
    } else if suffix.starts_with("ensures_") {
        "ensures"
    } else if suffix.starts_with("decreases_") {
        "decreases"
    } else if suffix.starts_with("modifies_") {
        "modifies"
    } else if suffix.starts_with("after_") {
        "after"
    } else if suffix.starts_with("satisfies_") {
        "satisfies"
    } else {
        suffix
    };
    Some((target, kind))
}

fn select_entry_for_id<'a>(
    matches: &[&'a CandidateEvidence],
    req_pointer_width: u32,
) -> &'a CandidateEvidence {
    // Fail closed if ANY candidate entry for this ID failed/was stale/non-discharged;
    // otherwise select the entry with exact config match (or first entry to report mismatch).
    matches
        .iter()
        .find(|e| e.status == ObligationStatus::Failed || !e.freshly_verified_or_replayed)
        .or_else(|| {
            matches
                .iter()
                .find(|e| e.target_pointer_width == req_pointer_width)
        })
        .copied()
        .unwrap_or(matches[0])
}

fn visibility_preserved(req: &RequiredObligation, entry: &CandidateEvidence) -> bool {
    !(req.block_visibility == BlockVisibility::Public
        && entry.block_visibility != BlockVisibility::Public)
        && !(req.target_visibility == BlockVisibility::Public
            && entry.target_visibility != BlockVisibility::Public)
}

fn deps_match_req(req: &RequiredObligation, entry: &CandidateEvidence) -> bool {
    match (&req.contract_deps_fp, &entry.contract_deps_fp) {
        (Some(old_fp), Some(new_fp)) => old_fp == new_fp,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn contract_fields_match_req(req: &RequiredObligation, entry: &CandidateEvidence) -> bool {
    match (&req.public_contract, &entry.public_contract) {
        (Some(old), Some(new)) => {
            old.target == new.target
                && !(old.target_visibility == BlockVisibility::Public
                    && new.target_visibility != BlockVisibility::Public)
                && old.signature_fp == new.signature_fp
                && old.model_domain_fp == new.model_domain_fp
                && old.quantifier_shape_fp == new.quantifier_shape_fp
                && old.writes == new.writes
                && old.exits == new.exits
                && old.env_requires == new.env_requires
                && old.requires_clauses == new.requires_clauses
                && old.ensures_clauses == new.ensures_clauses
                && policy_strength_rank(new.min_policy) >= policy_strength_rank(old.min_policy)
                && new.assumptions.is_subset(&old.assumptions)
        }
        (Some(_), None) => false,
        _ => true,
    }
}

fn contract_exact_match_req(req: &RequiredObligation, entry: &CandidateEvidence) -> bool {
    !req.proposition_fp.is_empty()
        && entry.proposition_fp == req.proposition_fp
        && entry.precondition_fp == req.precondition_fp
        && deps_match_req(req, entry)
        && contract_fields_match_req(req, entry)
}

fn contract_compat_match_req(req: &RequiredObligation, entry: &CandidateEvidence) -> bool {
    if !deps_match_req(req, entry) {
        return false;
    }
    if let Some(just) = &entry.compat_proof {
        if let Some(baseline_contract) = &req.public_contract
            && &just.old_contract != baseline_contract
        {
            return false;
        }
        if let Some(candidate_contract) = &entry.public_contract
            && &just.new_contract != candidate_contract
        {
            return false;
        }
        matches!(
            check_public_compatibility(&just.old_contract, &just.new_contract),
            CompatVerdict::Compatible { .. }
        )
    } else if let (Some(old_pc), Some(new_pc)) = (&req.public_contract, &entry.public_contract) {
        matches!(
            check_public_compatibility(old_pc, new_pc),
            CompatVerdict::Compatible { .. }
        )
    } else {
        false
    }
}

/// Reconciles candidate evidence `C` against required release baseline `B` (`B ⊆ C`).
///
/// Always preserves `candidate.local_verdict` even when release authorization is blocked.
pub fn reconcile_release_set(
    baseline: &ReleaseBaseline,
    candidate: &CandidateReleaseView,
    require_non_empty: bool,
) -> ReleaseReconciliation {
    let mut violations = Vec::new();
    let mut satisfied_ids = Vec::new();

    if let Err(v) = baseline.verify_integrity() {
        violations.push(v);
    }

    if baseline.binding_encoding_version != RELEASE_BINDING_ENCODING_VERSION {
        let reason = if baseline.binding_encoding_version < RELEASE_BINDING_ENCODING_VERSION {
            format!(
                "release baseline `{}` uses legacy binding_encoding_version={} (current={}); re-generate and review baseline from the audited source before authorizing",
                baseline.baseline_id,
                baseline.binding_encoding_version,
                RELEASE_BINDING_ENCODING_VERSION
            )
        } else {
            format!(
                "release baseline `{}` uses unsupported future binding_encoding_version={} (current={}); upgrade verifier or re-generate baseline before authorizing",
                baseline.baseline_id,
                baseline.binding_encoding_version,
                RELEASE_BINDING_ENCODING_VERSION
            )
        };
        violations.push(ReleaseViolationKind::NeedsReview {
            id: baseline.baseline_id.clone(),
            reasons: vec![reason],
        });
        let baseline_sha256 = Some(
            baseline
                .baseline_sha256
                .clone()
                .unwrap_or_else(|| baseline.canonical_payload_sha256()),
        );
        return ReleaseReconciliation {
            authorized: false,
            local_verdict: candidate.local_verdict,
            baseline_id: baseline.baseline_id.clone(),
            baseline_source_path: None,
            baseline_sha256,
            required_count: baseline.required_obligations.len(),
            satisfied_ids,
            violations,
        };
    }

    if require_non_empty && baseline.required_obligations.is_empty() {
        violations.push(ReleaseViolationKind::EmptyRequiredSet);
    }

    // Group candidate entries strictly by unique obligation ID so duplicate entries for `A`
    // can NEVER substitute for missing `B`.
    let mut by_id: BTreeMap<&str, Vec<&CandidateEvidence>> = BTreeMap::new();
    for entry in &candidate.entries {
        by_id.entry(entry.id.as_str()).or_default().push(entry);
    }

    // Index unique `spec_clause::` candidate IDs by `(target, clause_kind)` to support benign
    // `#spec` block reordering (`[pub #spec f, #spec f]` <-> `[#spec f, pub #spec f]`) under
    // strict 1-to-1 injective matching (`used_candidate_ids` prevents any candidate obligation
    // from ever satisfying two baseline obligations).
    let mut spec_clause_ids_by_target_kind: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for &cand_id in by_id.keys() {
        if let Some((target, kind)) = parse_spec_clause_identity(cand_id) {
            spec_clause_ids_by_target_kind
                .entry((target, kind))
                .or_default()
                .push(cand_id);
        }
    }

    let mut matched_entries: Vec<Option<&CandidateEvidence>> =
        vec![None; baseline.required_obligations.len()];
    let mut used_candidate_ids: BTreeSet<&str> = BTreeSet::new();

    // Pass 1: exact obligation ID with preserved visibility and exact contract match.
    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        if let Some(matches) = by_id.get(req.id.as_str())
            && !used_candidate_ids.contains(req.id.as_str())
        {
            let entry = select_entry_for_id(matches, req.target_pointer_width);
            if visibility_preserved(req, entry) && contract_exact_match_req(req, entry) {
                matched_entries[idx] = Some(entry);
                used_candidate_ids.insert(entry.id.as_str());
            }
        }
    }

    // Pass 2a: reordered `spec_clause::` with exact `(target, clause_kind)`, exact block
    // visibility, preserved target visibility, and exact contract match.
    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        if matched_entries[idx].is_some() {
            continue;
        }
        let Some((target, kind)) = parse_spec_clause_identity(&req.id) else {
            continue;
        };
        let Some(cand_ids) = spec_clause_ids_by_target_kind.get(&(target, kind)) else {
            continue;
        };
        for &cand_id in cand_ids {
            if used_candidate_ids.contains(cand_id) {
                continue;
            }
            let entry = select_entry_for_id(&by_id[cand_id], req.target_pointer_width);
            if entry.block_visibility == req.block_visibility
                && visibility_preserved(req, entry)
                && contract_exact_match_req(req, entry)
            {
                matched_entries[idx] = Some(entry);
                used_candidate_ids.insert(cand_id);
                break;
            }
        }
    }

    // Pass 2b: reordered `spec_clause::` allowing visibility widening (`Private` -> `Public`)
    // with exact contract match.
    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        if matched_entries[idx].is_some() {
            continue;
        }
        let Some((target, kind)) = parse_spec_clause_identity(&req.id) else {
            continue;
        };
        let Some(cand_ids) = spec_clause_ids_by_target_kind.get(&(target, kind)) else {
            continue;
        };
        for &cand_id in cand_ids {
            if used_candidate_ids.contains(cand_id) {
                continue;
            }
            let entry = select_entry_for_id(&by_id[cand_id], req.target_pointer_width);
            if visibility_preserved(req, entry) && contract_exact_match_req(req, entry) {
                matched_entries[idx] = Some(entry);
                used_candidate_ids.insert(cand_id);
                break;
            }
        }
    }

    // Pass 3: reordered `spec_clause::` with preserved visibility, unchanged dependency closure,
    // and live §7.3 public compatibility (`CompatVerdict::Compatible`).
    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        if matched_entries[idx].is_some() {
            continue;
        }
        let Some((target, kind)) = parse_spec_clause_identity(&req.id) else {
            continue;
        };
        let Some(cand_ids) = spec_clause_ids_by_target_kind.get(&(target, kind)) else {
            continue;
        };
        for &cand_id in cand_ids {
            if used_candidate_ids.contains(cand_id) {
                continue;
            }
            let entry = select_entry_for_id(&by_id[cand_id], req.target_pointer_width);
            if visibility_preserved(req, entry) && contract_compat_match_req(req, entry) {
                matched_entries[idx] = Some(entry);
                used_candidate_ids.insert(cand_id);
                break;
            }
        }
    }

    // Pass 4: fallback to exact unused obligation ID so precise violation diagnostics
    // (`VisibilityReduced`, `IncompatibleContract`, `ConfigMismatch`, etc.) are reported.
    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        if matched_entries[idx].is_some() {
            continue;
        }
        if let Some(matches) = by_id.get(req.id.as_str())
            && !used_candidate_ids.contains(req.id.as_str())
        {
            let entry = select_entry_for_id(matches, req.target_pointer_width);
            matched_entries[idx] = Some(entry);
            used_candidate_ids.insert(entry.id.as_str());
        }
    }

    for (idx, req) in baseline.required_obligations.iter().enumerate() {
        let Some(entry) = matched_entries[idx] else {
            violations.push(ReleaseViolationKind::MissingRequired { id: req.id.clone() });
            continue;
        };

        let mut req_failed = false;

        // 0a. Spec-block public visibility preservation: a public required obligation MUST NOT
        //     be hidden behind a private `#spec` / `#lemma` / `#protocol` block!
        if req.block_visibility == BlockVisibility::Public
            && entry.block_visibility != BlockVisibility::Public
        {
            violations.push(ReleaseViolationKind::VisibilityReduced {
                id: req.id.clone(),
                required: req.block_visibility,
                actual: entry.block_visibility,
            });
            req_failed = true;
        }

        // 0b. Target item visibility preservation: a public target function/method/item MUST NOT
        //     be narrowed to private (`pub fn` -> `fn`) even if its `#spec` block stays `pub`!
        if req.target_visibility == BlockVisibility::Public
            && entry.target_visibility != BlockVisibility::Public
        {
            violations.push(ReleaseViolationKind::TargetVisibilityReduced {
                id: req.id.clone(),
                target: req.target.clone(),
                required: req.target_visibility,
                actual: entry.target_visibility,
            });
            req_failed = true;
        }

        // 1. Exact target pointer width / configuration match.
        if entry.target_pointer_width != req.target_pointer_width {
            violations.push(ReleaseViolationKind::ConfigMismatch {
                id: req.id.clone(),
                expected_pointer_width: req.target_pointer_width,
                actual_pointer_width: entry.target_pointer_width,
            });
            req_failed = true;
        }

        // 2. Freshness & dependency closure validity (never trust stale/expired/revoked evidence).
        if !entry.freshly_verified_or_replayed || !entry.dependency_closure_valid {
            let reason = if !entry.freshly_verified_or_replayed {
                "evidence was not freshly verified or independently replayed".to_owned()
            } else {
                "dependency closure does not match current snapshot".to_owned()
            };
            violations.push(ReleaseViolationKind::StaleEvidence {
                id: req.id.clone(),
                reason,
            });
            req_failed = true;
        }

        // 3. Discharged status, real ProofRecord evidence, and policy strength >= `req.min_policy`.
        let Some(status_policy) = achieved_policy_from_status(entry.status) else {
            violations.push(ReleaseViolationKind::StatusNotDischarged {
                id: req.id.clone(),
                status: entry.status,
            });
            req_failed = true;
            // Skip policy/vacuity checks when not even discharged.
            if req_failed {
                continue;
            }
            unreachable!()
        };
        if !entry.has_proof_evidence {
            violations.push(ReleaseViolationKind::MissingProofEvidence {
                id: req.id.clone(),
                status: entry.status,
            });
            req_failed = true;
        }
        let effective_achieved =
            if policy_strength_rank(entry.achieved_policy) < policy_strength_rank(status_policy) {
                entry.achieved_policy
            } else {
                status_policy
            };
        if !evidence_satisfies_policy(req.min_policy, effective_achieved, entry.status) {
            violations.push(ReleaseViolationKind::EvidenceDowngraded {
                id: req.id.clone(),
                required: req.min_policy,
                achieved: effective_achieved,
                status: entry.status,
            });
            req_failed = true;
        }

        // 4. Assumptions subset of `req.allowed_assumptions`.
        let unauthorized: BTreeSet<String> = entry
            .used_assumptions
            .difference(&req.allowed_assumptions)
            .cloned()
            .collect();
        if !unauthorized.is_empty() {
            violations.push(ReleaseViolationKind::UnauthorizedAssumptions {
                id: req.id.clone(),
                unauthorized,
            });
            req_failed = true;
        }

        // 5. Non-vacuity check when required.
        if req.require_non_vacuous && !entry.vacuity_checked {
            violations.push(ReleaseViolationKind::VacuityUnchecked { id: req.id.clone() });
            req_failed = true;
        }

        // 6. Exact proposition, precondition, contract dependency closure, and public contract
        //    field match OR live §7.3 public compatibility check (NEVER skip signature_fp or
        //    transitive contract dependency checks!).
        let prop_matches =
            !req.proposition_fp.is_empty() && entry.proposition_fp == req.proposition_fp;
        let pre_matches = entry.precondition_fp == req.precondition_fp;
        let deps_match = match (&req.contract_deps_fp, &entry.contract_deps_fp) {
            (Some(old_fp), Some(new_fp)) => old_fp == new_fp,
            (Some(_), None) => false,
            (None, _) => true,
        };
        let contract_fields_match = match (&req.public_contract, &entry.public_contract) {
            (Some(old), Some(new)) => {
                old.target == new.target
                    && !(old.target_visibility == BlockVisibility::Public
                        && new.target_visibility != BlockVisibility::Public)
                    && old.signature_fp == new.signature_fp
                    && old.model_domain_fp == new.model_domain_fp
                    && old.quantifier_shape_fp == new.quantifier_shape_fp
                    && old.writes == new.writes
                    && old.exits == new.exits
                    && old.env_requires == new.env_requires
                    && old.requires_clauses == new.requires_clauses
                    && old.ensures_clauses == new.ensures_clauses
                    && policy_strength_rank(new.min_policy) >= policy_strength_rank(old.min_policy)
                    && new.assumptions.is_subset(&old.assumptions)
            }
            (Some(_), None) => false,
            _ => true,
        };
        if !(prop_matches && pre_matches && deps_match && contract_fields_match) {
            if let Some(just) = &entry.compat_proof {
                // If baseline/candidate carry authoritative `public_contract` summaries, verify
                // the justification matches both endpoints (never trust forged contracts!).
                if let Some(baseline_contract) = &req.public_contract
                    && &just.old_contract != baseline_contract
                {
                    violations.push(ReleaseViolationKind::IncompatibleContract {
                        id: req.id.clone(),
                        reasons: vec![
                            "compatibility justification old_contract does not match baseline public_contract".to_owned(),
                        ],
                    });
                    req_failed = true;
                } else if let Some(candidate_contract) = &entry.public_contract
                    && &just.new_contract != candidate_contract
                {
                    violations.push(ReleaseViolationKind::IncompatibleContract {
                        id: req.id.clone(),
                        reasons: vec![
                            "compatibility justification new_contract does not match candidate public_contract".to_owned(),
                        ],
                    });
                    req_failed = true;
                } else {
                    match check_public_compatibility(&just.old_contract, &just.new_contract) {
                        CompatVerdict::Compatible { .. } => {
                            if !deps_match {
                                violations.push(ReleaseViolationKind::NeedsReview {
                                    id: req.id.clone(),
                                    reasons: vec![format!(
                                        "contract semantic dependency closure changed (expected contract_deps_fp={:?}; got {:?})",
                                        req.contract_deps_fp, entry.contract_deps_fp
                                    )],
                                });
                                req_failed = true;
                            }
                        }
                        CompatVerdict::NeedsReview { reasons } => {
                            violations.push(ReleaseViolationKind::NeedsReview {
                                id: req.id.clone(),
                                reasons,
                            });
                            req_failed = true;
                        }
                        CompatVerdict::Incompatible { reasons } => {
                            violations.push(ReleaseViolationKind::IncompatibleContract {
                                id: req.id.clone(),
                                reasons,
                            });
                            req_failed = true;
                        }
                    }
                }
            } else if let (Some(old_pc), Some(new_pc)) =
                (&req.public_contract, &entry.public_contract)
            {
                match check_public_compatibility(old_pc, new_pc) {
                    CompatVerdict::Compatible { .. } => {
                        if !deps_match {
                            violations.push(ReleaseViolationKind::NeedsReview {
                                id: req.id.clone(),
                                reasons: vec![format!(
                                    "contract semantic dependency closure changed (expected contract_deps_fp={:?}; got {:?})",
                                    req.contract_deps_fp, entry.contract_deps_fp
                                )],
                            });
                            req_failed = true;
                        }
                    }
                    CompatVerdict::NeedsReview { reasons } => {
                        violations.push(ReleaseViolationKind::NeedsReview {
                            id: req.id.clone(),
                            reasons,
                        });
                        req_failed = true;
                    }
                    CompatVerdict::Incompatible { reasons } => {
                        violations.push(ReleaseViolationKind::IncompatibleContract {
                            id: req.id.clone(),
                            reasons,
                        });
                        req_failed = true;
                    }
                }
            } else {
                let reason = if !deps_match && prop_matches && pre_matches && contract_fields_match
                {
                    format!(
                        "contract semantic dependency closure changed (expected contract_deps_fp={:?}; got {:?})",
                        req.contract_deps_fp, entry.contract_deps_fp
                    )
                } else {
                    format!(
                        "proposition/precondition/contract changed (expected prop={}, pre={}, deps={:?}; got prop={}, pre={}, deps={:?}) without public compatibility justification",
                        req.proposition_fp,
                        req.precondition_fp,
                        req.contract_deps_fp,
                        entry.proposition_fp,
                        entry.precondition_fp,
                        entry.contract_deps_fp
                    )
                };
                violations.push(ReleaseViolationKind::NeedsReview {
                    id: req.id.clone(),
                    reasons: vec![reason],
                });
                req_failed = true;
            }
        }

        if !req_failed {
            satisfied_ids.push(req.id.clone());
        }
    }

    let baseline_sha256 = Some(
        baseline
            .baseline_sha256
            .clone()
            .unwrap_or_else(|| baseline.canonical_payload_sha256()),
    );
    ReleaseReconciliation {
        authorized: violations.is_empty(),
        local_verdict: candidate.local_verdict,
        baseline_id: baseline.baseline_id.clone(),
        baseline_source_path: None,
        baseline_sha256,
        required_count: baseline.required_obligations.len(),
        satisfied_ids,
        violations,
    }
}

// ============================================================================
// §7.3 Public Commitment Compatibility Checker
// ============================================================================

/// Checks whether a candidate public contract `new` is backward-compatible with an existing
/// baseline public contract `old` (§7.3).
///
/// Compatibility holds ONLY when:
/// 1. Target and signature fingerprints are identical, and target visibility is not narrowed
///    from `public` to `private`.
/// 2. Precondition is weakened or equivalent (`old.requires ⇒ new.requires`).
/// 3. Postcondition is strengthened or equivalent under old precondition
///    (`(old.requires ∧ new.ensures) ⇒ old.ensures`).
/// 4. Environment/`stable` requirements are not strengthened (`new.env_requires ⊆ old.env_requires`).
/// 5. Writes footprint is not expanded (`new.writes ⊆ old.writes`).
/// 6. Exit/trap surface is not expanded (`new.exits ⊆ old.exits`).
/// 7. Proof policy is not weakened and no unauthorized assumptions are introduced.
/// 8. Referenced `#model`/domain definitions and quantifier shapes are unchanged (otherwise
///    flagged as `NeedsReview`, NEVER silently passed).
pub fn check_public_compatibility(
    old: &PublicContractSummary,
    new: &PublicContractSummary,
) -> CompatVerdict {
    let mut hard_errors = Vec::new();
    let mut review_reasons = Vec::new();

    if old.target != new.target {
        hard_errors.push(format!(
            "target mismatch: baseline `{}` vs candidate `{}`",
            old.target, new.target
        ));
    }
    if old.target_visibility == BlockVisibility::Public
        && new.target_visibility != BlockVisibility::Public
    {
        hard_errors.push(format!(
            "target visibility reduced for `{}` from `{}` to `{}`",
            old.target,
            old.target_visibility.as_str(),
            new.target_visibility.as_str()
        ));
    }
    if old.signature_fp != new.signature_fp {
        hard_errors.push(format!(
            "signature/type fingerprint changed from `{}` to `{}`",
            old.signature_fp, new.signature_fp
        ));
    }

    let extra_env: Vec<&String> = new.env_requires.difference(&old.env_requires).collect();
    if !extra_env.is_empty() {
        hard_errors.push(format!(
            "stronger env/stable requirements introduced: {:?}",
            extra_env
        ));
    }
    let extra_writes: Vec<&String> = new.writes.difference(&old.writes).collect();
    if !extra_writes.is_empty() {
        hard_errors.push(format!(
            "relaxed/expanded writes footprint: {:?}",
            extra_writes
        ));
    }
    let extra_exits: Vec<&String> = new.exits.difference(&old.exits).collect();
    if !extra_exits.is_empty() {
        hard_errors.push(format!("relaxed/expanded exits surface: {:?}", extra_exits));
    }
    if policy_strength_rank(new.min_policy) < policy_strength_rank(old.min_policy) {
        hard_errors.push(format!(
            "weakened proof policy from `{}` to `{}`",
            old.min_policy.as_str(),
            new.min_policy.as_str()
        ));
    }
    let extra_assumptions: Vec<&String> = new.assumptions.difference(&old.assumptions).collect();
    if !extra_assumptions.is_empty() {
        hard_errors.push(format!(
            "unauthorized new assumptions introduced: {:?}",
            extra_assumptions
        ));
    }

    if old.model_domain_fp != new.model_domain_fp {
        review_reasons.push(format!(
            "referenced model/domain definition fingerprint changed (`{}` -> `{}`)",
            old.model_domain_fp, new.model_domain_fp
        ));
    }
    if old.quantifier_shape_fp != new.quantifier_shape_fp {
        review_reasons.push(format!(
            "quantifier shape fingerprint changed (`{}` -> `{}`)",
            old.quantifier_shape_fp, new.quantifier_shape_fp
        ));
    }

    // Parse clauses using `zil-syntax`'s official formal parser (single syntax authority).
    let old_req = parse_conjunction(&old.requires_clauses);
    let new_req = parse_conjunction(&new.requires_clauses);
    let old_ens = parse_conjunction(&old.ensures_clauses);
    let new_ens = parse_conjunction(&new.ensures_clauses);

    // 1. Precondition weakening: old_requires => new_requires
    match (&old_req, &new_req) {
        (Ok(old_r), Ok(new_r)) => match check_conjunction_implies(old_r, new_r) {
            ImplicationOutcome::Proved => {}
            ImplicationOutcome::Refuted(msg) => {
                hard_errors.push(format!(
                    "precondition strengthened (old requires !⇒ new requires): {msg}"
                ));
            }
            ImplicationOutcome::Unknown(msg) => {
                review_reasons.push(format!(
                    "cannot automatically prove old requires ⇒ new requires: {msg}"
                ));
            }
        },
        (Err(e), _) | (_, Err(e)) => {
            review_reasons.push(format!(
                "unable to parse requires clause for compatibility check: {e}"
            ));
        }
    }

    // 2. Postcondition strengthening under old precondition: (old_requires && new_ensures) => old_ensures
    match (&old_req, &new_ens, &old_ens) {
        (Ok(old_r), Ok(new_e), Ok(old_e)) => {
            let mut premises = Vec::with_capacity(old_r.len() + new_e.len());
            premises.extend(old_r.iter().cloned());
            premises.extend(new_e.iter().cloned());
            match check_conjunction_implies(&premises, old_e) {
                ImplicationOutcome::Proved => {}
                ImplicationOutcome::Refuted(msg) => {
                    hard_errors.push(format!(
                        "postcondition weakened ((old requires ∧ new ensures) !⇒ old ensures): {msg}"
                    ));
                }
                ImplicationOutcome::Unknown(msg) => {
                    review_reasons.push(format!(
                        "cannot automatically prove (old requires ∧ new ensures) ⇒ old ensures: {msg}"
                    ));
                }
            }
        }
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            review_reasons.push(format!(
                "unable to parse ensures clause for compatibility check: {e}"
            ));
        }
    }

    if !hard_errors.is_empty() {
        return CompatVerdict::Incompatible {
            reasons: hard_errors,
        };
    }
    if !review_reasons.is_empty() {
        return CompatVerdict::NeedsReview {
            reasons: review_reasons,
        };
    }
    CompatVerdict::Compatible {
        reason: "signature, precondition weakening, postcondition strengthening, effects, policy, and assumptions verified compatible".to_owned(),
    }
}

enum ImplicationOutcome {
    Proved,
    Refuted(String),
    Unknown(String),
}

fn parse_formal_expr_via_syntax(expr_src: &str) -> Result<FormalExpr, String> {
    let wrapped = format!("#lemma _compat_clause() {{\n    ensures {expr_src}\n}}\n");
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "<compat>.zilp", wrapped);
    let items = parse_zilp_source(&unit).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    let first = items
        .first()
        .ok_or_else(|| "empty formal expression".to_owned())?;
    let decl = parse_formal_item(first).map_err(|e| e.message)?;
    match decl {
        FormalDecl::Lemma(l) if l.ensures.len() == 1 => Ok(l.ensures.into_iter().next().unwrap()),
        _ => Err("failed to extract formal expression".to_owned()),
    }
}

fn parse_conjunction(clauses: &[String]) -> Result<Vec<FormalExpr>, String> {
    let mut out = Vec::new();
    for raw in clauses {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expr = parse_formal_expr_via_syntax(trimmed)?;
        flatten_and(expr, &mut out);
    }
    Ok(out)
}

fn flatten_and(expr: FormalExpr, out: &mut Vec<FormalExpr>) {
    match expr {
        FormalExpr::Bool(true) => {}
        FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs,
            rhs,
        } => {
            flatten_and(*lhs, out);
            flatten_and(*rhs, out);
        }
        other => out.push(normalize_atom(other)),
    }
}

/// Normalizes symmetric comparisons (`c <= x` -> `x >= c`, `b == a` -> canonical order) so
/// syntactically flipped clauses match cleanly.
fn normalize_atom(expr: FormalExpr) -> FormalExpr {
    match expr {
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = normalize_atom(*lhs);
            let r = normalize_atom(*rhs);
            if eval_const_int(&l).is_some() && matches!(r, FormalExpr::Ident(_)) {
                match op {
                    FormalBinOp::Lt => FormalExpr::Binary {
                        op: FormalBinOp::Gt,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    FormalBinOp::Le => FormalExpr::Binary {
                        op: FormalBinOp::Ge,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    FormalBinOp::Gt => FormalExpr::Binary {
                        op: FormalBinOp::Lt,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    FormalBinOp::Ge => FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    FormalBinOp::Eq => FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    FormalBinOp::Ne => FormalExpr::Binary {
                        op: FormalBinOp::Ne,
                        lhs: Box::new(r),
                        rhs: Box::new(l),
                    },
                    _ => FormalExpr::Binary {
                        op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                    },
                }
            } else {
                FormalExpr::Binary {
                    op,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                }
            }
        }
        other => other,
    }
}

#[derive(Default, Clone, Debug)]
struct IntInterval {
    lower: Option<i128>,
    upper: Option<i128>,
}

impl IntInterval {
    fn tighten_lower(&mut self, v: i128) {
        self.lower = Some(self.lower.map_or(v, |cur| cur.max(v)));
    }

    fn tighten_upper(&mut self, v: i128) {
        self.upper = Some(self.upper.map_or(v, |cur| cur.min(v)));
    }

    fn is_empty(&self) -> bool {
        matches!((self.lower, self.upper), (Some(l), Some(u)) if l > u)
    }
}

fn eval_const_int(e: &FormalExpr) -> Option<i128> {
    match e {
        FormalExpr::Int(fi) => fi.to_string().parse::<i128>().ok(),
        FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr,
        } => eval_const_int(expr).and_then(i128::checked_neg),
        _ => None,
    }
}

fn extract_var_intervals(premises: &[FormalExpr]) -> BTreeMap<String, IntInterval> {
    let mut map: BTreeMap<String, IntInterval> = BTreeMap::new();
    for p in premises {
        if let FormalExpr::Binary { op, lhs, rhs } = p
            && let (FormalExpr::Ident(var), Some(c)) = (lhs.as_ref(), eval_const_int(rhs))
        {
            let iv = map.entry(var.clone()).or_default();
            match op {
                FormalBinOp::Ge => iv.tighten_lower(c),
                FormalBinOp::Gt => {
                    if let Some(c1) = c.checked_add(1) {
                        iv.tighten_lower(c1);
                    }
                }
                FormalBinOp::Le => iv.tighten_upper(c),
                FormalBinOp::Lt => {
                    if let Some(c1) = c.checked_sub(1) {
                        iv.tighten_upper(c1);
                    }
                }
                FormalBinOp::Eq => {
                    iv.tighten_lower(c);
                    iv.tighten_upper(c);
                }
                _ => {}
            }
        }
    }
    map
}

fn interval_implies_goal(
    intervals: &BTreeMap<String, IntInterval>,
    goal: &FormalExpr,
) -> Option<bool> {
    let FormalExpr::Binary { op, lhs, rhs } = goal else {
        return None;
    };
    let (FormalExpr::Ident(var), Some(c)) = (lhs.as_ref(), eval_const_int(rhs)) else {
        return None;
    };
    let iv = intervals.get(var);
    match op {
        FormalBinOp::Ge => {
            if iv.and_then(|i| i.lower).is_some_and(|l| l >= c) {
                Some(true)
            } else {
                None
            }
        }
        FormalBinOp::Gt => {
            let need = c.checked_add(1)?;
            if iv.and_then(|i| i.lower).is_some_and(|l| l >= need) {
                Some(true)
            } else {
                None
            }
        }
        FormalBinOp::Le => {
            if iv.and_then(|i| i.upper).is_some_and(|u| u <= c) {
                Some(true)
            } else {
                None
            }
        }
        FormalBinOp::Lt => {
            let need = c.checked_sub(1)?;
            if iv.and_then(|i| i.upper).is_some_and(|u| u <= need) {
                Some(true)
            } else {
                None
            }
        }
        FormalBinOp::Eq => {
            if iv.is_some_and(|i| i.lower == Some(c) && i.upper == Some(c)) {
                Some(true)
            } else {
                None
            }
        }
        FormalBinOp::Ne => {
            if iv.is_some_and(|i| i.lower.is_some_and(|l| l > c) || i.upper.is_some_and(|u| u < c))
            {
                Some(true)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn has_uninterpreted_or_quantifier(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Quant { .. }
        | FormalExpr::Call { .. }
        | FormalExpr::MethodCall { .. }
        | FormalExpr::Lambda { .. }
        | FormalExpr::Field { .. }
        | FormalExpr::Index { .. }
        | FormalExpr::Slice { .. }
        | FormalExpr::Deref(_)
        | FormalExpr::Old(_)
        | FormalExpr::Final(_)
        | FormalExpr::Contribution(_) => true,
        FormalExpr::Unary { expr, .. } | FormalExpr::Cast { expr, .. } => {
            has_uninterpreted_or_quantifier(expr)
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            has_uninterpreted_or_quantifier(lhs) || has_uninterpreted_or_quantifier(rhs)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            has_uninterpreted_or_quantifier(cond)
                || has_uninterpreted_or_quantifier(then_br)
                || has_uninterpreted_or_quantifier(else_br)
        }
        FormalExpr::ListLit(xs) => xs.iter().any(has_uninterpreted_or_quantifier),
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

fn collect_free_vars(e: &FormalExpr, vars: &mut BTreeSet<String>) {
    match e {
        FormalExpr::Ident(name) => {
            vars.insert(name.clone());
        }
        FormalExpr::Unary { expr, .. } | FormalExpr::Cast { expr, .. } => {
            collect_free_vars(expr, vars);
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_free_vars(lhs, vars);
            collect_free_vars(rhs, vars);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_free_vars(cond, vars);
            collect_free_vars(then_br, vars);
            collect_free_vars(else_br, vars);
        }
        _ => {}
    }
}

fn collect_interesting_consts(e: &FormalExpr, out: &mut BTreeSet<i128>) {
    if let Some(c) = eval_const_int(e) {
        out.insert(c);
        if let Some(p) = c.checked_add(1) {
            out.insert(p);
        }
        if let Some(m) = c.checked_sub(1) {
            out.insert(m);
        }
        return;
    }
    match e {
        FormalExpr::Unary { expr, .. } | FormalExpr::Cast { expr, .. } => {
            collect_interesting_consts(expr, out);
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_interesting_consts(lhs, out);
            collect_interesting_consts(rhs, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_interesting_consts(cond, out);
            collect_interesting_consts(then_br, out);
            collect_interesting_consts(else_br, out);
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum EvalVal {
    Int(i128),
    Bool(bool),
}

fn eval_pure_expr(e: &FormalExpr, env: &BTreeMap<String, i128>) -> Option<EvalVal> {
    match e {
        FormalExpr::Bool(b) => Some(EvalVal::Bool(*b)),
        FormalExpr::Int(_) => Some(EvalVal::Int(eval_const_int(e)?)),
        FormalExpr::Ident(name) => Some(EvalVal::Int(*env.get(name)?)),
        FormalExpr::Unary { op, expr } => match (op, eval_pure_expr(expr, env)?) {
            (FormalUnOp::Not, EvalVal::Bool(b)) => Some(EvalVal::Bool(!b)),
            (FormalUnOp::Neg, EvalVal::Int(v)) => Some(EvalVal::Int(v.checked_neg()?)),
            _ => None,
        },
        FormalExpr::Binary { op, lhs, rhs } => {
            let lv = eval_pure_expr(lhs, env)?;
            let rv = eval_pure_expr(rhs, env)?;
            match (op, lv, rv) {
                (FormalBinOp::Add, EvalVal::Int(a), EvalVal::Int(b)) => {
                    Some(EvalVal::Int(a.checked_add(b)?))
                }
                (FormalBinOp::Sub, EvalVal::Int(a), EvalVal::Int(b)) => {
                    Some(EvalVal::Int(a.checked_sub(b)?))
                }
                (FormalBinOp::Mul, EvalVal::Int(a), EvalVal::Int(b)) => {
                    Some(EvalVal::Int(a.checked_mul(b)?))
                }
                (FormalBinOp::Div, EvalVal::Int(a), EvalVal::Int(b)) if b != 0 => {
                    Some(EvalVal::Int(a.checked_div(b)?))
                }
                (FormalBinOp::Mod, EvalVal::Int(a), EvalVal::Int(b)) if b != 0 => {
                    Some(EvalVal::Int(a.checked_rem(b)?))
                }
                (FormalBinOp::Eq, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a == b)),
                (FormalBinOp::Ne, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a != b)),
                (FormalBinOp::Lt, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a < b)),
                (FormalBinOp::Le, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a <= b)),
                (FormalBinOp::Gt, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a > b)),
                (FormalBinOp::Ge, EvalVal::Int(a), EvalVal::Int(b)) => Some(EvalVal::Bool(a >= b)),
                (FormalBinOp::Eq, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(a == b))
                }
                (FormalBinOp::Ne, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(a != b))
                }
                (FormalBinOp::And, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(a && b))
                }
                (FormalBinOp::Or, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(a || b))
                }
                (FormalBinOp::Implies, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(!a || b))
                }
                (FormalBinOp::Iff, EvalVal::Bool(a), EvalVal::Bool(b)) => {
                    Some(EvalVal::Bool(a == b))
                }
                _ => None,
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => match eval_pure_expr(cond, env)? {
            EvalVal::Bool(true) => eval_pure_expr(then_br, env),
            EvalVal::Bool(false) => eval_pure_expr(else_br, env),
            EvalVal::Int(_) => None,
        },
        _ => None,
    }
}

fn find_counterexample(premises: &[FormalExpr], goal: &FormalExpr) -> Option<String> {
    if has_uninterpreted_or_quantifier(goal) || premises.iter().any(has_uninterpreted_or_quantifier)
    {
        return None;
    }
    let mut vars = BTreeSet::new();
    collect_free_vars(goal, &mut vars);
    for p in premises {
        collect_free_vars(p, &mut vars);
    }
    let var_list: Vec<String> = vars.into_iter().collect();
    if var_list.len() > 4 {
        return None;
    }
    let mut formula_vals: BTreeSet<i128> = BTreeSet::new();
    collect_interesting_consts(goal, &mut formula_vals);
    for p in premises {
        collect_interesting_consts(p, &mut formula_vals);
    }
    let mut candidates: Vec<i128> = formula_vals.iter().copied().take(14).collect();
    for v in [-10, -1, 0, 1, 2, 10] {
        if !formula_vals.contains(&v) && candidates.len() < 20 {
            candidates.push(v);
        }
    }

    fn search(
        idx: usize,
        vars: &[String],
        candidates: &[i128],
        env: &mut BTreeMap<String, i128>,
        premises: &[FormalExpr],
        goal: &FormalExpr,
        budget: &mut usize,
    ) -> Option<String> {
        if *budget == 0 {
            return None;
        }
        if idx == vars.len() {
            *budget -= 1;
            let all_premises_true = premises
                .iter()
                .all(|p| matches!(eval_pure_expr(p, env), Some(EvalVal::Bool(true))));
            if all_premises_true && matches!(eval_pure_expr(goal, env), Some(EvalVal::Bool(false)))
            {
                let binding = env
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Some(format!("counterexample ({binding})"));
            }
            return None;
        }
        for &val in candidates {
            env.insert(vars[idx].clone(), val);
            if let Some(ce) = search(idx + 1, vars, candidates, env, premises, goal, budget) {
                return Some(ce);
            }
        }
        env.remove(&vars[idx]);
        None
    }

    let mut env = BTreeMap::new();
    let mut budget = 4096usize;
    search(
        0,
        &var_list,
        &candidates,
        &mut env,
        premises,
        goal,
        &mut budget,
    )
}

fn check_conjunction_implies(premises: &[FormalExpr], goals: &[FormalExpr]) -> ImplicationOutcome {
    if goals.is_empty() {
        return ImplicationOutcome::Proved;
    }
    let intervals = extract_var_intervals(premises);
    if intervals.values().any(IntInterval::is_empty) {
        return ImplicationOutcome::Unknown(
            "premise interval appears unsatisfiable (vacuity requires manual review)".to_owned(),
        );
    }

    let mut unknowns = Vec::new();
    for g in goals {
        if matches!(g, FormalExpr::Bool(true)) {
            continue;
        }
        if premises.iter().any(|p| p == g) {
            continue;
        }
        if interval_implies_goal(&intervals, g) == Some(true) {
            continue;
        }
        if let Some(ce) = find_counterexample(premises, g) {
            return ImplicationOutcome::Refuted(ce);
        }
        unknowns.push(format!("{g:?}"));
    }
    if unknowns.is_empty() {
        ImplicationOutcome::Proved
    } else {
        ImplicationOutcome::Unknown(format!("unproved goal clause(s): {}", unknowns.join(", ")))
    }
}

/// Renders structured JSON output for `zil prove --json`, incorporating v3 `policy`,
/// `policy_verdict`, and optional `release_reconciliation`.
pub fn render_prove_cli_json(
    proved: &ProvedModule,
    verification_runs: Option<usize>,
    telemetry: Option<zil_base::telemetry::InvocationCounts>,
    use_policy_verdict: bool,
    reconciliation: Option<&ReleaseReconciliation>,
) -> String {
    let base = proved.trust_ledger.to_json_with_telemetry(
        &proved.metrics,
        proved.level,
        proved.strict,
        verification_runs,
        telemetry,
    );
    let body = base.strip_suffix('}').unwrap_or(&base);
    let effective_verdict = if use_policy_verdict {
        proved.policy_verdict()
    } else {
        proved.verdict()
    };

    // If policy_verdict differs from legacy verdict, rewrite the leading `"status":...,"verdict":...,`
    // prefix cleanly so JSON consumers see the exact effective verdict.
    let updated_body = if use_policy_verdict {
        let old_verdict = proved.verdict();
        let old_prefix = format!(
            "{{\"status\":{},\"verdict\":{},",
            json_string(old_verdict.as_str()),
            json_string(old_verdict.as_str())
        );
        let new_prefix = format!(
            "{{\"status\":{},\"verdict\":{},",
            json_string(effective_verdict.as_str()),
            json_string(effective_verdict.as_str())
        );
        if let Some(rest) = body.strip_prefix(&old_prefix) {
            format!("{new_prefix}{rest}")
        } else {
            body.to_owned()
        }
    } else {
        body.to_owned()
    };

    let release_field = match reconciliation {
        Some(r) => {
            let mut extra = format!(",\"release_reconciliation\":{}", r.to_json());
            if let Some(path) = &r.baseline_source_path {
                extra.push_str(&format!(",\"baseline_source_path\":{}", json_string(path)));
            }
            if let Some(sha) = &r.baseline_sha256 {
                extra.push_str(&format!(",\"baseline_sha256\":{}", json_string(sha)));
            }
            extra
        }
        None => String::new(),
    };
    format!(
        "{updated_body},\"policy\":{},\"policy_verdict\":{}{release_field}}}",
        json_string(proved.policy.as_str()),
        json_string(proved.policy_verdict().as_str()),
    )
}

/// Helper for formatting [`ProveMetrics`] as compact JSON when needed outside `TrustLedger`.
pub fn prove_metrics_to_json(m: &ProveMetrics) -> String {
    let adapter = match m.verifier_adapter_loc {
        Some(n) => n.to_string(),
        None => "null".to_owned(),
    };
    format!(
        concat!(
            "{{\"program_loc\":{},\"spec_loc\":{},\"manual_proof_loc\":{},",
            "\"auto_generated_proof_loc\":{},\"generated_vc_count\":{},",
            "\"generated_smt_lines\":{},\"exported_lean_lines\":{},",
            "\"alethe_proof_steps\":{},\"kernel_proof_steps\":{},",
            "\"verifier_adapter_loc\":{},\"unproved_obligations\":{},",
            "\"trusted_axioms\":{},\"prove_ms\":{}}}"
        ),
        m.program_loc,
        m.spec_loc,
        m.manual_proof_loc,
        m.auto_generated_proof_loc,
        m.generated_vc_count,
        m.generated_smt_lines,
        m.exported_lean_lines,
        m.alethe_proof_steps,
        m.kernel_proof_steps,
        adapter,
        m.unproved_obligations,
        m.trusted_axioms,
        m.prove_ms
    )
}

// ============================================================================
// Pure-Rust JSON Parser & Serialization Helpers (zero external crate deps)
// ============================================================================

fn fp_str(b: &mut FingerprintBuilder, s: &str) {
    b.update(&(s.len() as u64).to_le_bytes());
    b.update(s.as_bytes());
}

fn json_str_list(items: &[String]) -> String {
    items
        .iter()
        .map(|s| json_string(s))
        .collect::<Vec<_>>()
        .join(",")
}

fn json_str_set(items: &BTreeSet<String>) -> String {
    items
        .iter()
        .map(|s| json_string(s))
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Clone, Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(m) => Some(m),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(v) => Some(v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }
}

fn req_str(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("missing or non-string field `{key}`"))
}

fn opt_str(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("field `{key}` must be a string or null")),
    }
}

fn req_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("missing or non-integer field `{key}`"))
}

fn opt_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<bool>, String> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("field `{key}` must be a boolean")),
    }
}

fn opt_str_vec(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Vec<String>, String> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(JsonValue::Array(arr)) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| format!("non-string element in `{key}`"))
            })
            .collect(),
        Some(_) => Err(format!("field `{key}` must be an array of strings")),
    }
}

fn opt_str_set(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<BTreeSet<String>, String> {
    Ok(opt_str_vec(obj, key)?.into_iter().collect())
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| "unexpected end of JSON input".to_owned())?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::Str),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_int(),
            other => Err(format!(
                "unexpected JSON byte 0x{other:02x} at {}",
                self.pos
            )),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid JSON literal at {}", self.pos))
        }
    }

    fn parse_int(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(format!("invalid JSON number at {start}"));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_owned())?;
        let n = s
            .parse::<i64>()
            .map_err(|e| format!("invalid JSON integer `{s}`: {e}"))?;
        Ok(JsonValue::Int(n))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err("unterminated escape in JSON string".to_owned());
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "truncated \\uXXXX escape".to_owned())?;
                            self.pos += 4;
                            let hex_str = std::str::from_utf8(hex)
                                .map_err(|_| "invalid UTF-8 in \\u escape".to_owned())?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|_| format!("invalid hex escape `\\u{hex_str}`"))?;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| format!("invalid unicode scalar 0x{code:04x}"))?;
                            out.push(ch);
                        }
                        other => return Err(format!("invalid JSON escape \\0x{other:02x}")),
                    }
                }
                c if c < 0x20 => {
                    return Err("unescaped control character in JSON string".to_owned());
                }
                _ => {
                    // Rewind 1 byte and decode a full UTF-8 char cleanly.
                    self.pos -= 1;
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                    let ch = rest
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected EOF in JSON string".to_owned())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' in JSON array at {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' after object key at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => {
                    return Err(format!(
                        "expected ',' or '}}' in JSON object at {}",
                        self.pos
                    ));
                }
            }
        }
    }
}

fn parse_json(raw: &str) -> Result<JsonValue, String> {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut parser = JsonParser::new(trimmed);
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes in JSON at offset {}", parser.pos));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_contract(requires: &[&str], ensures: &[&str]) -> PublicContractSummary {
        PublicContractSummary {
            target: "inc_pos".to_owned(),
            target_visibility: BlockVisibility::Public,
            signature_fp: "sig_fp_v1".to_owned(),
            requires_clauses: requires.iter().map(|s| (*s).to_owned()).collect(),
            ensures_clauses: ensures.iter().map(|s| (*s).to_owned()).collect(),
            env_requires: BTreeSet::new(),
            writes: BTreeSet::new(),
            exits: BTreeSet::new(),
            min_policy: ProofPolicy::StrictHybrid,
            assumptions: BTreeSet::new(),
            model_domain_fp: "model_v1".to_owned(),
            quantifier_shape_fp: "quant_v1".to_owned(),
        }
    }

    #[test]
    fn baseline_json_roundtrip_and_integrity_check() {
        let baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "rel-2026-12".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![RequiredObligation {
                id: "spec::inc_pos::ensures[0]".to_owned(),
                target: "inc_pos".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "prop_a".to_owned(),
                precondition_fp: "pre_a".to_owned(),
                target_pointer_width: 64,
                min_policy: ProofPolicy::StrictHybrid,
                allowed_assumptions: BTreeSet::new(),
                require_non_vacuous: true,
                contract_deps_fp: Some("deps_v1".to_owned()),
                public_contract: Some(sample_contract(&["x >= 0"], &["result > 0"])),
            }],
        }
        .with_integrity_hash();

        let json = baseline.to_json();
        let parsed = ReleaseBaseline::from_json(&json).expect("roundtrip parse");
        assert_eq!(parsed, baseline);
        assert!(parsed.verify_integrity().is_ok());

        let mut tampered = parsed;
        tampered.required_obligations[0].min_policy = ProofPolicy::Bounded;
        assert!(matches!(
            tampered.verify_integrity(),
            Err(ReleaseViolationKind::BaselineIntegrityFailed { .. })
        ));
    }

    #[test]
    fn public_compat_weakening_requires_and_strengthening_ensures() {
        let old = sample_contract(&["0 <= x && x < 100"], &["result >= 0"]);
        let new_weak_req = sample_contract(&["0 <= x"], &["result >= 0 && result == x + 1"]);
        assert!(matches!(
            check_public_compatibility(&old, &new_weak_req),
            CompatVerdict::Compatible { .. }
        ));

        let new_strong_req = sample_contract(&["10 <= x && x < 100"], &["result >= 0"]);
        assert!(matches!(
            check_public_compatibility(&old, &new_strong_req),
            CompatVerdict::Incompatible { .. }
        ));

        let old_strict_ens = sample_contract(&["x >= 0"], &["result > 0"]);
        let new_weak_ens = sample_contract(&["x >= 0"], &["result >= 0"]);
        assert!(matches!(
            check_public_compatibility(&old_strict_ens, &new_weak_ens),
            CompatVerdict::Incompatible { .. }
        ));

        let mut model_changed = old.clone();
        model_changed.model_domain_fp = "model_v2".to_owned();
        assert!(matches!(
            check_public_compatibility(&old, &model_changed),
            CompatVerdict::NeedsReview { .. }
        ));

        let mut vis_narrowed = old.clone();
        vis_narrowed.target_visibility = BlockVisibility::Private;
        assert!(matches!(
            check_public_compatibility(&old, &vis_narrowed),
            CompatVerdict::Incompatible { .. }
        ));
    }

    #[test]
    fn reconcile_never_skips_signature_or_contract_checks_when_prop_and_pre_match() {
        let old_pc = sample_contract(&["__zil_fp_0 < 2147483647"], &[]);
        let mut new_pc = old_pc.clone();
        new_pc.signature_fp = "sig_fp_v2_i8".to_owned();

        let baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "sig-check-v1".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![RequiredObligation {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "same_prop_fp".to_owned(),
                precondition_fp: "same_pre_fp".to_owned(),
                target_pointer_width: 64,
                min_policy: ProofPolicy::StrictHybrid,
                allowed_assumptions: BTreeSet::new(),
                require_non_vacuous: true,
                contract_deps_fp: Some("model_v1".to_owned()),
                public_contract: Some(old_pc),
            }],
        }
        .with_integrity_hash();

        let cand = CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![CandidateEvidence {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "same_prop_fp".to_owned(),
                precondition_fp: "same_pre_fp".to_owned(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedAlethe,
                has_proof_evidence: true,
                contract_deps_fp: Some("model_v1".to_owned()),
                public_contract: Some(new_pc),
                compat_proof: None,
            }],
        };

        let rec = reconcile_release_set(&baseline, &cand, true);
        assert!(
            !rec.authorized,
            "signature_fp mismatch must block even when proposition_fp and precondition_fp match"
        );
        assert!(rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::IncompatibleContract { reasons, .. }
                if reasons.iter().any(|r| r.contains("signature/type fingerprint changed"))
        )));

        // Also check verify_baseline_unchanged catches tampering with public_contract.signature_fp.
        let reviewed_bytes = baseline.to_json().into_bytes();
        let mut tampered = baseline.clone();
        tampered.required_obligations[0]
            .public_contract
            .as_mut()
            .unwrap()
            .signature_fp = "sig_fp_tampered".to_owned();
        tampered = tampered.with_integrity_hash();
        let tampered_bytes = tampered.to_json().into_bytes();
        assert!(matches!(
            verify_baseline_unchanged(&reviewed_bytes, &tampered_bytes),
            Err(ReleaseViolationKind::BaselineTampered { ref reason })
                if reason.contains("altered public_contract.signature_fp")
        ));

        // Also check verify_baseline_unchanged catches tampering with target_visibility.
        let mut tampered_vis = baseline.clone();
        tampered_vis.required_obligations[0].target_visibility = BlockVisibility::Private;
        tampered_vis = tampered_vis.with_integrity_hash();
        let tampered_vis_bytes = tampered_vis.to_json().into_bytes();
        assert!(matches!(
            verify_baseline_unchanged(&reviewed_bytes, &tampered_vis_bytes),
            Err(ReleaseViolationKind::BaselineTampered { ref reason })
                if reason.contains("downgraded target_visibility")
        ));

        // Also check verify_baseline_unchanged catches tampering with contract_deps_fp.
        let mut tampered_deps = baseline;
        tampered_deps.required_obligations[0].contract_deps_fp = Some("deps_tampered".to_owned());
        tampered_deps = tampered_deps.with_integrity_hash();
        let tampered_deps_bytes = tampered_deps.to_json().into_bytes();
        assert!(matches!(
            verify_baseline_unchanged(&reviewed_bytes, &tampered_deps_bytes),
            Err(ReleaseViolationKind::BaselineTampered { ref reason })
                if reason.contains("altered contract_deps_fp")
        ));
    }

    #[test]
    fn canonicalize_formal_expr_params_disjoint_namespaces_capture_free() {
        use crate::spec_ir::{canonical_param_name, canonicalize_formal_expr_params};
        use zil_syntax::formal::FormalQuant;

        let mut pmap = BTreeMap::new();
        pmap.insert("a".to_owned(), canonical_param_name(0));
        pmap.insert("b".to_owned(), canonical_param_name(1));

        // 1. Free `a` -> `__zil_fp_0`, `result` stays `result`, field `.a` stays `.a`,
        //    callee `a(...)` stays `a(...)`, bound `forall a: i32 => a == b` renames binder
        //    `a` -> `__zil_qb_0` (shadowing param `a`) while free `b` -> `__zil_fp_1`.
        let expr = FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Call {
                    callee: "a".to_owned(),
                    args: vec![FormalExpr::Field {
                        base: Box::new(FormalExpr::Ident("a".to_owned())),
                        name: "a".to_owned(),
                    }],
                }),
            }),
            rhs: Box::new(FormalExpr::Quant {
                kind: FormalQuant::Forall,
                var: "a".to_owned(),
                ty: "i32".to_owned(),
                body: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: Box::new(FormalExpr::Ident("a".to_owned())),
                    rhs: Box::new(FormalExpr::Ident("b".to_owned())),
                }),
            }),
        };
        let canon = canonicalize_formal_expr_params(&expr, &pmap);
        let formatted = format_formal_expr(&canon);
        assert_eq!(
            formatted,
            "((result == a((__zil_fp_0.a))) && (forall __zil_qb_0: i32 => (__zil_qb_0 == __zil_fp_1)))"
        );
        assert!(
            parse_formal_expr_via_syntax(&formatted).is_ok(),
            "canonicalized expr must round-trip through parse_formal_item: {formatted}"
        );

        // 2. Boss P0-2 capture avoidance: binder named `__zil_param_0` OR `__zil_fp_0` OR `__zil_qb_0`
        //    NEVER collides with function parameter `a` (`__zil_fp_0`)!
        for binder in ["__zil_param_0", "__zil_fp_0", "__zil_qb_0"] {
            let orig = FormalExpr::Quant {
                kind: FormalQuant::Exists,
                var: binder.to_owned(),
                ty: "u8".to_owned(),
                body: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                    rhs: Box::new(FormalExpr::Ident("a".to_owned())),
                }),
            };
            let cand = FormalExpr::Quant {
                kind: FormalQuant::Exists,
                var: binder.to_owned(),
                ty: "u8".to_owned(),
                body: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                    rhs: Box::new(FormalExpr::Ident(binder.to_owned())),
                }),
            };
            let orig_s = format_formal_expr(&canonicalize_formal_expr_params(&orig, &pmap));
            let cand_s = format_formal_expr(&canonicalize_formal_expr_params(&cand, &pmap));
            assert_eq!(orig_s, "(exists __zil_qb_0: u8 => (result == __zil_fp_0))");
            assert_eq!(cand_s, "(exists __zil_qb_0: u8 => (result == __zil_qb_0))");
            assert_ne!(orig_s, cand_s);
        }

        // 3. Free user identifiers starting with `__zil_` are escaped into `__zil_u_*`,
        //    disjoint from BOTH `__zil_fp_*` and `__zil_qb_*`.
        let free_reserved = FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: Box::new(FormalExpr::Ident("__zil_fp_0".to_owned())),
            rhs: Box::new(FormalExpr::Ident("__zil_qb_0".to_owned())),
        };
        assert_eq!(
            format_formal_expr(&canonicalize_formal_expr_params(&free_reserved, &pmap)),
            "(__zil_u___zil_fp_0 == __zil_u___zil_qb_0)"
        );

        // 4. Nested binders increment De Bruijn depth cleanly.
        let nested = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "i32".to_owned(),
            body: Box::new(FormalExpr::Quant {
                kind: FormalQuant::Exists,
                var: "y".to_owned(),
                ty: "u8".to_owned(),
                body: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                    rhs: Box::new(FormalExpr::Ident("y".to_owned())),
                }),
            }),
        };
        assert_eq!(
            format_formal_expr(&canonicalize_formal_expr_params(&nested, &BTreeMap::new())),
            "(forall __zil_qb_0: i32 => (exists __zil_qb_1: u8 => (__zil_qb_0 == __zil_qb_1)))"
        );
    }

    #[test]
    fn legacy_v1_and_v2_baselines_trigger_needs_review_not_false_incompatible() {
        let legacy_json = r#"{
            "schema_version": 1,
            "baseline_id": "legacy-v1-baseline",
            "baseline_sha256": null,
            "required_obligations": [{
                "id": "spec_clause::next::no_trap",
                "target": "next",
                "block_visibility": "public",
                "proposition_fp": "legacy_prop",
                "precondition_fp": "legacy_pre",
                "target_pointer_width": 64,
                "min_policy": "strict-hybrid",
                "allowed_assumptions": [],
                "require_non_vacuous": true,
                "public_contract": {
                    "target": "next",
                    "signature_fp": "sig_v1",
                    "requires_clauses": ["a < 100"],
                    "ensures_clauses": [],
                    "env_requires": [],
                    "writes": [],
                    "exits": [],
                    "min_policy": "strict-hybrid",
                    "assumptions": [],
                    "model_domain_fp": "m1",
                    "quantifier_shape_fp": "q1"
                }
            }]
        }"#;
        let baseline = ReleaseBaseline::from_json(legacy_json).expect("parse legacy v1 json");
        assert_eq!(baseline.binding_encoding_version, 1);
        assert!(baseline.verify_integrity().is_ok());

        let cand = CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![CandidateEvidence {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "v3_prop".to_owned(),
                precondition_fp: "v3_pre".to_owned(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedAlethe,
                has_proof_evidence: true,
                contract_deps_fp: Some("deps_v3".to_owned()),
                public_contract: Some(sample_contract(&["__zil_fp_0 < 100"], &[])),
                compat_proof: None,
            }],
        };

        let rec = reconcile_release_set(&baseline, &cand, true);
        assert!(!rec.authorized);
        assert_eq!(rec.local_verdict, ProveVerdict::Proved);
        assert!(rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, reasons }
                if id == "legacy-v1-baseline"
                    && reasons.iter().any(|r| r.contains("legacy binding_encoding_version=1"))
        )));
        assert!(
            !rec.violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
            "legacy v1 baseline must emit NeedsReview, NOT bogus IncompatibleContract: {:?}",
            rec.violations
        );

        // Also check legacy v2 baseline (explicit binding_encoding_version=2 without contract_deps_fp)
        // verifies integrity hash cleanly and emits NeedsReview migration diagnostic!
        let mut legacy_v2 = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: 2,
            baseline_id: "legacy-v2-baseline".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![RequiredObligation {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "v2_prop".to_owned(),
                precondition_fp: "v2_pre".to_owned(),
                target_pointer_width: 64,
                min_policy: ProofPolicy::StrictHybrid,
                allowed_assumptions: BTreeSet::new(),
                require_non_vacuous: true,
                contract_deps_fp: None,
                public_contract: Some(sample_contract(&["__zil_fp_0 < 100"], &[])),
            }],
        }
        .with_integrity_hash();
        let v2_json = legacy_v2.to_json();
        let parsed_v2 = ReleaseBaseline::from_json(&v2_json).expect("parse v2 json");
        assert_eq!(parsed_v2.binding_encoding_version, 2);
        assert!(parsed_v2.verify_integrity().is_ok());
        legacy_v2 = parsed_v2;
        let rec_v2 = reconcile_release_set(&legacy_v2, &cand, true);
        assert!(!rec_v2.authorized);
        assert_eq!(rec_v2.local_verdict, ProveVerdict::Proved);
        assert!(rec_v2.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, reasons }
                if id == "legacy-v2-baseline"
                    && reasons.iter().any(|r| r.contains("legacy binding_encoding_version=2"))
        )));
        assert!(
            !rec_v2
                .violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::BaselineIntegrityFailed { .. }))
        );
    }

    #[test]
    fn non_auto_compat_contract_deps_change_triggers_needs_review() {
        let baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "deps-non-auto-v3".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![RequiredObligation {
                id: "spec_clause::loop_fn::decreases_0".to_owned(),
                target: "loop_fn".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "same_prop".to_owned(),
                precondition_fp: "same_pre".to_owned(),
                target_pointer_width: 64,
                min_policy: ProofPolicy::StrictHybrid,
                allowed_assumptions: BTreeSet::new(),
                require_non_vacuous: true,
                contract_deps_fp: Some("deps_hash_old".to_owned()),
                public_contract: None,
            }],
        }
        .with_integrity_hash();

        let cand = CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![CandidateEvidence {
                id: "spec_clause::loop_fn::decreases_0".to_owned(),
                target: "loop_fn".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "same_prop".to_owned(),
                precondition_fp: "same_pre".to_owned(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedAlethe,
                has_proof_evidence: true,
                contract_deps_fp: Some("deps_hash_new".to_owned()),
                public_contract: None,
                compat_proof: None,
            }],
        };

        let rec = reconcile_release_set(&baseline, &cand, true);
        assert!(
            !rec.authorized,
            "contract_deps_fp change on non-auto-compat obligation must block release"
        );
        assert_eq!(rec.local_verdict, ProveVerdict::Proved);
        assert!(rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, reasons }
                if id == "spec_clause::loop_fn::decreases_0"
                    && reasons.iter().any(|r| r.contains("contract semantic dependency closure changed"))
        )));
    }

    #[test]
    fn legacy_v3_baseline_verifies_integrity_and_emits_needs_review_migration() {
        let legacy_v3 = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: 3,
            baseline_id: "legacy-v3-baseline".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![RequiredObligation {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "v3_prop".to_owned(),
                precondition_fp: "v3_pre".to_owned(),
                target_pointer_width: 64,
                min_policy: ProofPolicy::StrictHybrid,
                allowed_assumptions: BTreeSet::new(),
                require_non_vacuous: true,
                contract_deps_fp: Some("deps_v3".to_owned()),
                public_contract: Some(sample_contract(&["__zil_fp_0 < 100"], &[])),
            }],
        }
        .with_integrity_hash();

        let v3_json = legacy_v3.to_json();
        let parsed_v3 = ReleaseBaseline::from_json(&v3_json).expect("parse v3 json");
        assert_eq!(parsed_v3.binding_encoding_version, 3);
        assert!(parsed_v3.verify_integrity().is_ok());

        let cand = CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![CandidateEvidence {
                id: "spec_clause::next::no_trap".to_owned(),
                target: "next".to_owned(),
                block_visibility: BlockVisibility::Public,
                target_visibility: BlockVisibility::Public,
                proposition_fp: "v4_prop".to_owned(),
                precondition_fp: "v4_pre".to_owned(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedAlethe,
                has_proof_evidence: true,
                contract_deps_fp: Some("deps_v4".to_owned()),
                public_contract: Some(sample_contract(&["__zil_fp_0 < 100"], &[])),
                compat_proof: None,
            }],
        };

        let rec = reconcile_release_set(&parsed_v3, &cand, true);
        assert!(!rec.authorized);
        assert_eq!(rec.local_verdict, ProveVerdict::Proved);
        assert!(rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, reasons }
                if id == "legacy-v3-baseline"
                    && reasons.iter().any(|r| r.contains("legacy binding_encoding_version=3"))
        )));
        assert!(
            !rec.violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::BaselineIntegrityFailed { .. }))
        );
    }

    #[test]
    fn unified_result_binding_identity_distinguishes_entry_param_and_quantifier_binder() {
        use crate::spec_ir::{
            canonical_param_name, canonicalize_formal_expr_params,
            canonicalize_formal_expr_with_result_mode,
        };
        use zil_syntax::formal::FormalQuant;

        // 1. Entry parameter named `result` at index 0 vs index 1.
        let mut pmap_first = BTreeMap::new();
        pmap_first.insert("result".to_owned(), canonical_param_name(0));
        pmap_first.insert("x".to_owned(), canonical_param_name(1));

        let mut pmap_second = BTreeMap::new();
        pmap_second.insert("x".to_owned(), canonical_param_name(0));
        pmap_second.insert("result".to_owned(), canonical_param_name(1));

        // Postcondition `result == old(result)`: LHS is return value `result`, RHS is entry param!
        let post_expr = FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: Box::new(FormalExpr::Ident("result".to_owned())),
            rhs: Box::new(FormalExpr::Old(Box::new(FormalExpr::Ident(
                "result".to_owned(),
            )))),
        };
        let post_first =
            format_formal_expr(&canonicalize_formal_expr_params(&post_expr, &pmap_first));
        let post_second =
            format_formal_expr(&canonicalize_formal_expr_params(&post_expr, &pmap_second));
        assert_eq!(post_first, "(result == old(__zil_fp_0))");
        assert_eq!(post_second, "(result == old(__zil_fp_1))");
        assert_ne!(post_first, post_second);

        // Precondition `result < 100`: `result_is_return_value = false` -> resolves to entry param!
        let pre_expr = FormalExpr::Binary {
            op: FormalBinOp::Lt,
            lhs: Box::new(FormalExpr::Ident("result".to_owned())),
            rhs: Box::new(FormalExpr::Int(100i64.into())),
        };
        let pre_first = format_formal_expr(&canonicalize_formal_expr_with_result_mode(
            &pre_expr,
            &pmap_first,
            false,
        ));
        let pre_second = format_formal_expr(&canonicalize_formal_expr_with_result_mode(
            &pre_expr,
            &pmap_second,
            false,
        ));
        assert_eq!(pre_first, "(__zil_fp_0 < 100)");
        assert_eq!(pre_second, "(__zil_fp_1 < 100)");
        assert_ne!(pre_first, pre_second);

        // 2. Quantifier binder named `result` MUST shadow return value `result` (f21cc367f regression).
        let q_p = FormalExpr::Quant {
            kind: FormalQuant::Exists,
            var: "p".to_owned(),
            ty: "u8".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Int(7i64.into())),
            }),
        };
        let q_result = FormalExpr::Quant {
            kind: FormalQuant::Exists,
            var: "result".to_owned(),
            ty: "u8".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Int(7i64.into())),
            }),
        };
        let s_p = format_formal_expr(&canonicalize_formal_expr_params(&q_p, &BTreeMap::new()));
        let s_result = format_formal_expr(&canonicalize_formal_expr_params(
            &q_result,
            &BTreeMap::new(),
        ));
        assert_eq!(s_p, "(exists __zil_qb_0: u8 => (result == 7))");
        assert_eq!(s_result, "(exists __zil_qb_0: u8 => (__zil_qb_0 == 7))");
        assert_ne!(s_p, s_result);
    }

    #[test]
    fn independent_public_model_release_contracts_visibility_delete_edit_and_alpha_rename() {
        use crate::spec_ir::{
            ImplBinding, SpecModule, TraitContract, collect_obligation_spec_meta,
        };
        use zil_base::Span;
        use zil_syntax::formal::{FormalOrigin, ModelFnDecl};

        let make_model = |name: &str, param: &str, body_ident: &str, is_public: bool| ModelFnDecl {
            name: name.to_owned(),
            generics: Vec::new(),
            params: vec![(param.to_owned(), "i32".to_owned())],
            return_ty: Some("i32".to_owned()),
            body: Some(FormalExpr::Ident(body_ident.to_owned())),
            is_public,
            origin: FormalOrigin::Inline,
            span: Span::new(FileId(0), 0, 0),
        };

        // Check `collect_obligation_spec_meta` emits `model::*`, `model::trait::*`, `model::impl::*`
        // with alpha-invariant `proposition_fp` and `signature_fp`.
        let mut spec_a = SpecModule::default();
        spec_a.item_visibility.insert("T".to_owned(), true);
        spec_a.item_visibility.insert("S".to_owned(), true);
        spec_a.models.push(make_model("refval", "x", "x", true));
        spec_a.models.push(make_model("unused", "a", "a", true));
        spec_a.trait_contracts.push(TraitContract {
            trait_name: "T".to_owned(),
            models: vec![make_model("tm", "x", "x", false)],
            method_specs: Vec::new(),
            laws: Vec::new(),
        });
        spec_a.impl_bindings.push(ImplBinding {
            trait_name: "T".to_owned(),
            target_type: "S".to_owned(),
            method_names: Vec::new(),
            models: vec![make_model("tm", "x", "x", false)],
            proofs: Vec::new(),
            laws: Vec::new(),
        });

        let mut spec_alpha = spec_a.clone();
        spec_alpha.models[0] = make_model("refval", "z", "z", true);

        let meta_a = collect_obligation_spec_meta(&spec_a);
        let meta_alpha = collect_obligation_spec_meta(&spec_alpha);
        assert!(meta_a.contains_key("model::refval"));
        assert!(meta_a.contains_key("model::unused"));
        assert!(meta_a.contains_key("model::trait::T::tm"));
        assert!(meta_a.contains_key("model::impl::T::S::tm"));
        assert!(meta_a["model::trait::T::tm"].is_public);
        assert!(meta_a["model::impl::T::S::tm"].is_public);
        assert_eq!(
            meta_a["model::refval"].proposition_fp, meta_alpha["model::refval"].proposition_fp,
            "alpha-renaming model param x -> z must preserve proposition_fp"
        );
        assert_eq!(
            meta_a["model::refval"].signature_fp, meta_alpha["model::refval"].signature_fp,
            "alpha-renaming model param x -> z must preserve signature_fp"
        );

        // Now verify release reconciliation matrix for `model::refval` and `model::unused`.
        let req_refval = RequiredObligation {
            id: "model::refval".to_owned(),
            target: "refval".to_owned(),
            block_visibility: BlockVisibility::Public,
            target_visibility: BlockVisibility::Public,
            proposition_fp: meta_a["model::refval"].proposition_fp.clone(),
            precondition_fp: meta_a["model::refval"].precondition_fp.clone(),
            target_pointer_width: 64,
            min_policy: ProofPolicy::StrictHybrid,
            allowed_assumptions: BTreeSet::new(),
            require_non_vacuous: true,
            contract_deps_fp: Some("deps_empty".to_owned()),
            public_contract: None,
        };
        let req_unused = RequiredObligation {
            id: "model::unused".to_owned(),
            target: "unused".to_owned(),
            block_visibility: BlockVisibility::Public,
            target_visibility: BlockVisibility::Public,
            proposition_fp: meta_a["model::unused"].proposition_fp.clone(),
            precondition_fp: meta_a["model::unused"].precondition_fp.clone(),
            target_pointer_width: 64,
            min_policy: ProofPolicy::StrictHybrid,
            allowed_assumptions: BTreeSet::new(),
            require_non_vacuous: true,
            contract_deps_fp: Some("deps_empty".to_owned()),
            public_contract: None,
        };
        let baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "model-contract-v4".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![req_refval, req_unused],
        }
        .with_integrity_hash();

        let make_model_cand =
            |id: &str, target: &str, vis: BlockVisibility, prop_fp: &str| CandidateEvidence {
                id: id.to_owned(),
                target: target.to_owned(),
                block_visibility: vis,
                target_visibility: vis,
                proposition_fp: prop_fp.to_owned(),
                precondition_fp: meta_a[id].precondition_fp.clone(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedKernel,
                has_proof_evidence: true,
                contract_deps_fp: Some("deps_empty".to_owned()),
                public_contract: None,
                compat_proof: None,
            };

        // 1. Alpha-renamed `refval(x -> z)` + unchanged `unused` -> AUTHORIZED!
        let rec_alpha = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![
                    make_model_cand(
                        "model::refval",
                        "refval",
                        BlockVisibility::Public,
                        &meta_alpha["model::refval"].proposition_fp,
                    ),
                    make_model_cand(
                        "model::unused",
                        "unused",
                        BlockVisibility::Public,
                        &meta_a["model::unused"].proposition_fp,
                    ),
                ],
            },
            true,
        );
        assert!(
            rec_alpha.authorized,
            "alpha-renamed public #model must authorize: {:?}",
            rec_alpha.violations
        );

        // 2. `pub #model refval` narrowed to private `#model refval` -> VisibilityReduced!
        let rec_vis = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![
                    make_model_cand(
                        "model::refval",
                        "refval",
                        BlockVisibility::Private,
                        &meta_a["model::refval"].proposition_fp,
                    ),
                    make_model_cand(
                        "model::unused",
                        "unused",
                        BlockVisibility::Public,
                        &meta_a["model::unused"].proposition_fp,
                    ),
                ],
            },
            true,
        );
        assert!(!rec_vis.authorized);
        assert!(rec_vis.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced { id, .. } if id == "model::refval"
        )));

        // 3. Unreferenced public `model::unused` deleted -> MissingRequired!
        let rec_del = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![make_model_cand(
                    "model::refval",
                    "refval",
                    BlockVisibility::Public,
                    &meta_a["model::refval"].proposition_fp,
                )],
            },
            true,
        );
        assert!(!rec_del.authorized);
        assert!(rec_del.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::MissingRequired { id } if id == "model::unused"
        )));

        // 4. `model::refval` body/signature changed -> NeedsReview!
        let mut spec_mut = spec_a;
        spec_mut.models[0].body = Some(FormalExpr::Binary {
            op: FormalBinOp::Add,
            lhs: Box::new(FormalExpr::Ident("x".to_owned())),
            rhs: Box::new(FormalExpr::Int(1i64.into())),
        });
        let meta_mut = collect_obligation_spec_meta(&spec_mut);
        assert_ne!(
            meta_a["model::refval"].proposition_fp,
            meta_mut["model::refval"].proposition_fp
        );
        let rec_mut = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![
                    make_model_cand(
                        "model::refval",
                        "refval",
                        BlockVisibility::Public,
                        &meta_mut["model::refval"].proposition_fp,
                    ),
                    make_model_cand(
                        "model::unused",
                        "unused",
                        BlockVisibility::Public,
                        &meta_a["model::unused"].proposition_fp,
                    ),
                ],
            },
            true,
        );
        assert!(!rec_mut.authorized);
        assert!(rec_mut.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, .. } if id == "model::refval"
        )));
    }

    #[test]
    fn spec_clause_reordering_is_strictly_injective_and_preserves_visibility() {
        let pc_eq = sample_contract(&[], &["result == __zil_fp_0"]);
        let pc_ge = sample_contract(&[], &["result >= __zil_fp_0"]);

        let req_pub = RequiredObligation {
            id: "spec_clause::f::b0::ensures_0".to_owned(),
            target: "f".to_owned(),
            block_visibility: BlockVisibility::Public,
            target_visibility: BlockVisibility::Public,
            proposition_fp: "prop_eq".to_owned(),
            precondition_fp: "pre_empty".to_owned(),
            target_pointer_width: 64,
            min_policy: ProofPolicy::StrictHybrid,
            allowed_assumptions: BTreeSet::new(),
            require_non_vacuous: true,
            contract_deps_fp: Some("deps_1".to_owned()),
            public_contract: Some(pc_eq.clone()),
        };
        let req_priv = RequiredObligation {
            id: "spec_clause::f::b1::ensures_0".to_owned(),
            target: "f".to_owned(),
            block_visibility: BlockVisibility::Private,
            target_visibility: BlockVisibility::Public,
            proposition_fp: "prop_ge".to_owned(),
            precondition_fp: "pre_empty".to_owned(),
            target_pointer_width: 64,
            min_policy: ProofPolicy::StrictHybrid,
            allowed_assumptions: BTreeSet::new(),
            require_non_vacuous: true,
            contract_deps_fp: Some("deps_1".to_owned()),
            public_contract: Some(pc_ge.clone()),
        };
        let baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "reorder-v4".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![req_pub.clone(), req_priv],
        }
        .with_integrity_hash();

        let mk_cand = |id: &str, vis: BlockVisibility, prop: &str, pc: PublicContractSummary| {
            CandidateEvidence {
                id: id.to_owned(),
                target: "f".to_owned(),
                block_visibility: vis,
                target_visibility: BlockVisibility::Public,
                proposition_fp: prop.to_owned(),
                precondition_fp: "pre_empty".to_owned(),
                target_pointer_width: 64,
                achieved_policy: ProofPolicy::StrictHybrid,
                used_assumptions: BTreeSet::new(),
                freshly_verified_or_replayed: true,
                dependency_closure_valid: true,
                vacuity_checked: true,
                status: ObligationStatus::ProvedAlethe,
                has_proof_evidence: true,
                contract_deps_fp: Some("deps_1".to_owned()),
                public_contract: Some(pc),
                compat_proof: None,
            }
        };

        // 1. Swapping [pub #spec f, #spec f] -> [#spec f, pub #spec f] -> AUTHORIZED!
        let rec_swap = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![
                    mk_cand(
                        "spec_clause::f::b0::ensures_0",
                        BlockVisibility::Private,
                        "prop_ge",
                        pc_ge.clone(),
                    ),
                    mk_cand(
                        "spec_clause::f::b1::ensures_0",
                        BlockVisibility::Public,
                        "prop_eq",
                        pc_eq.clone(),
                    ),
                ],
            },
            true,
        );
        assert!(
            rec_swap.authorized,
            "swapping [pub #spec f, #spec f] <-> [#spec f, pub #spec f] must authorize: {:?}",
            rec_swap.violations
        );

        // 2. Narrowing pub #spec f to private (only private remains) -> VisibilityReduced!
        let rec_narrow = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![
                    mk_cand(
                        "spec_clause::f::b0::ensures_0",
                        BlockVisibility::Private,
                        "prop_eq",
                        pc_eq.clone(),
                    ),
                    mk_cand(
                        "spec_clause::f::b1::ensures_0",
                        BlockVisibility::Private,
                        "prop_ge",
                        pc_ge,
                    ),
                ],
            },
            true,
        );
        assert!(!rec_narrow.authorized);
        assert!(rec_narrow.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced { id, .. }
                if id == "spec_clause::f::b0::ensures_0"
        )));

        // 3. Deleting one of two `pub #spec f` blocks -> BLOCKED (strict 1-to-1 injective matching!).
        let mut req_pub_2 = req_pub.clone();
        req_pub_2.id = "spec_clause::f::b1::ensures_0".to_owned();
        let two_pub_baseline = ReleaseBaseline {
            schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
            binding_encoding_version: RELEASE_BINDING_ENCODING_VERSION,
            baseline_id: "two-pub-v4".to_owned(),
            baseline_sha256: None,
            required_obligations: vec![req_pub, req_pub_2],
        }
        .with_integrity_hash();
        let rec_del_one = reconcile_release_set(
            &two_pub_baseline,
            &CandidateReleaseView {
                module_name: "m".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![mk_cand(
                    "spec_clause::f::ensures_0",
                    BlockVisibility::Public,
                    "prop_eq",
                    pc_eq,
                )],
            },
            true,
        );
        assert!(
            !rec_del_one.authorized,
            "deleting one of two identical pub #spec blocks must be blocked (No Count Substitution)"
        );
        assert!(
            rec_del_one
                .violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::MissingRequired { .. }))
        );
    }
}
