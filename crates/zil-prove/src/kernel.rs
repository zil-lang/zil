//! Minimal First-Class Proof Kernel (K1–K8).
//!
//! Enforces:
//! - **K1 Constructibility**: every `Proof<P>` / `#lemma` / `#law` must be built solely
//!   from valid kernel proof terms, checked SMT/Lean receipts, or audited `#axiom`s.
//! - **K2 Termination**: every recursive `#lemma` requires structural induction (`induct`)
//!   with strictly smaller sub-term IH applications or a strictly decreasing `decreases`
//!   measure; bare self-recursion like `#lemma impossible() -> Proof<False> { impossible() }`
//!   is unconditionally rejected.
//! - **K3 Strict Positivity**: rejects non-strictly-positive logic inductive declarations.
//! - **K4 Non-Interference & Erasure**: verifies ghost parameters/fields in `SpecModule`
//!   are completely absent from `VerifiedModule` Body IR signatures and ADT layouts.
//! - **K5 State-Version Binding**: proofs parameterized by mutable state (`xs@v0`) are
//!   invalidated upon mutation (`xs@v1`) and cannot be reused without re-proof.
//! - **K6 Acyclic Dependency Graph**: Tarjan/DFS cycle check over all `#lemma` / `#law`
//!   dependencies rejects circular/mutual proofs.
//! - **K7 Substructural Separation**: strictly separates duplicable `Proof<P>` (Prop) from
//!   affine/linear `#ghost linear struct` resource tokens (Linear); forbids wrapping or
//!   extracting a linear ghost type inside `Proof<...>`.
//! - **K8 Structural Induction & Equational Checker**: verifies list/sequence structural
//!   induction (`induct a { base => ..., step => cases ... { true => ih, false => ih } }`),
//!   equational normalization (`filter`/`map`/`++` laws), `calc`, `rw`, `apply`, and
//!   Trait method contracts / `#law` obligations.

use crate::ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationStatus, ProofRecord, TrustLedger,
};
use crate::reuse::{
    LemmaDepSummary, ObservedProofGoal, OwnerDependencySlice, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, collect_proof_step_refs, compute_law_dependency_slice,
    compute_lemma_dependency_slice, fp_law_contract, fp_lemma_contract, goal_result_fp,
    normalize_pointer_width,
};
use crate::smt::{SmtSolver, SmtVc, check_vc_with_cache};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_syntax::formal::{
    FormalBinOp, FormalClause, FormalExpr, FormalUnOp, LemmaDecl, ModelFnDecl, ProofStep,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelViolation {
    K1UnconstructedProof {
        name: String,
        reason: String,
    },
    K2NonTerminatingLemma {
        name: String,
        reason: String,
    },
    K3NegativeInductive {
        name: String,
        reason: String,
    },
    K4GhostLeakage {
        item: String,
        reason: String,
    },
    K5StaleStateProof {
        proof_name: String,
        state: String,
        expected_ver: u32,
        actual_ver: u32,
    },
    K6CircularLemmaDependency {
        cycle: Vec<String>,
    },
    K7LinearInProp {
        context: String,
        linear_type: String,
    },
    K8ProofStepFailed {
        lemma: String,
        reason: String,
    },
    SmtBackendFailed {
        lemma: String,
        kind: FailureKind,
        reason: String,
    },
}

impl KernelViolation {
    pub fn failure_kind(&self) -> FailureKind {
        match self {
            Self::SmtBackendFailed { kind, .. } => *kind,
            _ => FailureKind::KernelViolation,
        }
    }
}

impl std::fmt::Display for KernelViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KernelViolation::K1UnconstructedProof { name, reason } => {
                write!(f, "[K1] unconstructed proof `{name}`: {reason}")
            }
            KernelViolation::K2NonTerminatingLemma { name, reason } => {
                write!(f, "[K2] non-terminating lemma `{name}`: {reason}")
            }
            KernelViolation::K3NegativeInductive { name, reason } => {
                write!(f, "[K3] non-strictly-positive inductive `{name}`: {reason}")
            }
            KernelViolation::K4GhostLeakage { item, reason } => {
                write!(
                    f,
                    "[K4] ghost erasure/non-interference violation on `{item}`: {reason}"
                )
            }
            KernelViolation::K5StaleStateProof {
                proof_name,
                state,
                expected_ver,
                actual_ver,
            } => write!(
                f,
                "[K5] stale state-bound proof `{proof_name}`: binds `{state}@v{expected_ver}`, current state is `{state}@v{actual_ver}`"
            ),
            KernelViolation::K6CircularLemmaDependency { cycle } => {
                write!(f, "[K6] circular lemma dependency: {}", cycle.join(" -> "))
            }
            KernelViolation::K7LinearInProp {
                context,
                linear_type,
            } => write!(
                f,
                "[K7] linear ghost resource `{linear_type}` cannot be wrapped or duplicated in `Proof<...>` ({context})"
            ),
            KernelViolation::K8ProofStepFailed { lemma, reason } => {
                write!(f, "[K8] proof check failed for `{lemma}`: {reason}")
            }
            KernelViolation::SmtBackendFailed { lemma, reason, .. } => {
                write!(f, "[K8-SMT] proof backend error for `{lemma}`: {reason}")
            }
        }
    }
}

/// Tracks logical state versions (`x@v0`, `x@v1`, ...) for K5 state-binding checks.
#[derive(Clone, Debug, Default)]
pub struct StateVersionTracker {
    versions: BTreeMap<String, u32>,
    proof_bindings: BTreeMap<String, (String, u32)>,
}

impl StateVersionTracker {
    pub fn snapshot(&mut self, state_name: &str) -> u32 {
        *self.versions.entry(state_name.to_owned()).or_insert(0)
    }
    pub fn bind_proof(&mut self, proof_name: &str, state_name: &str) -> u32 {
        let ver = self.snapshot(state_name);
        self.proof_bindings
            .insert(proof_name.to_owned(), (state_name.to_owned(), ver));
        ver
    }
    pub fn record_mutation(&mut self, state_name: &str) -> u32 {
        let entry = self.versions.entry(state_name.to_owned()).or_insert(0);
        *entry += 1;
        *entry
    }
    pub fn check_proof_fresh(&self, proof_name: &str) -> Result<(), KernelViolation> {
        if let Some((state, bound_ver)) = self.proof_bindings.get(proof_name) {
            let cur = self.versions.get(state).copied().unwrap_or(0);
            if cur != *bound_ver {
                return Err(KernelViolation::K5StaleStateProof {
                    proof_name: proof_name.to_owned(),
                    state: state.clone(),
                    expected_ver: *bound_ver,
                    actual_ver: cur,
                });
            }
        }
        Ok(())
    }
}

/// Checks K3 strict positivity on an inductive type constructor signature:
/// rejects any constructor where `type_name` appears to the left of an arrow `->`.
pub fn check_k3_strict_positivity(
    type_name: &str,
    ctor_param_types: &[&str],
) -> Result<(), KernelViolation> {
    for param_ty in ctor_param_types {
        if let Some((lhs, _rhs)) = param_ty.split_once("->")
            && lhs.contains(type_name)
        {
            return Err(KernelViolation::K3NegativeInductive {
                name: type_name.to_owned(),
                reason: format!(
                    "negative self-occurrence of `{type_name}` in constructor parameter `{param_ty}`"
                ),
            });
        }
    }
    Ok(())
}

/// Runs the full K1–K8 Proof Kernel over `spec` (cross-checked against `verified`),
/// recording checked lemmas, axioms, and violations into `ledger`.
pub fn check_proof_kernel(
    spec: &SpecModule,
    verified: Option<&VerifiedModule>,
    solver: SmtSolver,
    strict: bool,
    ledger: &mut TrustLedger,
) -> Vec<KernelViolation> {
    let mut stats = ProofReuseStats::default();
    let mut observed = Vec::new();
    let (violations, _) = check_proof_kernel_with_cache(
        spec,
        verified,
        solver,
        strict,
        64,
        ledger,
        None,
        &mut stats,
        &mut observed,
    );
    violations
}

/// Runs the full K1–K8 Proof Kernel with incremental proof reuse, per-lemma dependency slices,
/// and target `pointer_width`, returning `(violations, lemma_summaries)`.
#[allow(clippy::too_many_arguments)]
pub fn check_proof_kernel_with_cache(
    spec: &SpecModule,
    verified: Option<&VerifiedModule>,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> (Vec<KernelViolation>, BTreeMap<String, LemmaDepSummary>) {
    let pw = normalize_pointer_width(pointer_width);
    let mut violations = Vec::new();
    let mut lemma_summaries: BTreeMap<String, LemmaDepSummary> = BTreeMap::new();

    // Register every audited `#axiom` explicitly in TrustLedger (never hidden).
    for ax in &spec.axioms {
        ledger.axioms.push(AxiomEntry {
            name: ax.name.clone(),
            reason: ax.reason.clone(),
            module: spec.module_name.clone(),
        });
        ledger.record_obligation(
            format!("axiom::{}", ax.name),
            "proof-kernel",
            ObligationStatus::TrustedAxiom,
            ax.reason.clone(),
            None,
        );
    }

    // K4: Cross-check ghost erasure against VerifiedModule Body IR if present.
    if let Some(vm) = verified {
        let ir_mod = vm.module();
        for gf in &spec.ghost_fields {
            for ai in 0..ir_mod.tys.adt_count() {
                let adt = ir_mod.tys.adt(zil_ir::body::AdtId::from_index(ai));
                if adt.name == gf.struct_name || adt.name.ends_with(&format!(".{}", gf.struct_name))
                {
                    let leaked = adt
                        .variants
                        .iter()
                        .any(|v| v.fields.iter().any(|f| f.name == gf.field_name));
                    if leaked {
                        violations.push(KernelViolation::K4GhostLeakage {
                            item: format!("{}.{}", gf.struct_name, gf.field_name),
                            reason: "ghost struct field leaked into runtime Body IR ADT layout"
                                .to_owned(),
                        });
                    }
                }
            }
        }
        for gp in &spec.ghost_params {
            for f in &ir_mod.functions {
                if f.name == gp.fn_name || f.name.ends_with(&format!(".{}", gp.fn_name)) {
                    let leaked = f
                        .body
                        .locals
                        .iter()
                        .take(f.sig.params.len() + 1)
                        .any(|l| l.name.as_deref() == Some(gp.param_name.as_str()));
                    if leaked {
                        violations.push(KernelViolation::K4GhostLeakage {
                            item: format!("{}::{}", gp.fn_name, gp.param_name),
                            reason: "ghost parameter leaked into runtime Body IR signature"
                                .to_owned(),
                        });
                    }
                }
            }
        }
    }

    // K7: Substructural separation — forbid wrapping `#ghost linear struct` types inside `Proof<...>`.
    let linear_ghosts: BTreeSet<&str> = spec
        .ghost_structs
        .iter()
        .filter(|g| g.linear)
        .map(|g| g.name.as_str())
        .collect();
    for gp in &spec.ghost_params {
        if gp.is_proof {
            for lin in &linear_ghosts {
                if mentions_ident(&gp.prop_or_ty, lin) {
                    violations.push(KernelViolation::K7LinearInProp {
                        context: format!("parameter `{}` of `{}`", gp.param_name, gp.fn_name),
                        linear_type: (*lin).to_owned(),
                    });
                }
            }
        }
    }
    for lemma in &spec.lemmas {
        if let Some(rt) = &lemma.return_ty
            && rt.starts_with("Proof<")
        {
            for lin in &linear_ghosts {
                if mentions_ident(rt, lin) {
                    violations.push(KernelViolation::K7LinearInProp {
                        context: format!("lemma `{}` return type `{rt}`", lemma.name),
                        linear_type: (*lin).to_owned(),
                    });
                }
            }
        }
        for (pname, pty) in &lemma.params {
            if pty.starts_with("Proof<") {
                for lin in &linear_ghosts {
                    if mentions_ident(pty, lin) {
                        violations.push(KernelViolation::K7LinearInProp {
                            context: format!("lemma `{}` param `{pname}: {pty}`", lemma.name),
                            linear_type: (*lin).to_owned(),
                        });
                    }
                }
            }
        }
    }

    // K3: Check strict positivity on ghost struct field types (reject negative self-reference).
    for gs in &spec.ghost_structs {
        let field_tys: Vec<&str> = gs.fields.iter().map(|(_, ty)| ty.as_str()).collect();
        if let Err(v) = check_k3_strict_positivity(&gs.name, &field_tys) {
            violations.push(v);
        }
    }

    // K6: Build lemma/law dependency graph and reject cycles.
    let mut lemma_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let lemma_names: BTreeSet<String> = spec.lemmas.iter().map(|l| l.name.clone()).collect();
    for l in &spec.lemmas {
        let mut deps = BTreeSet::new();
        collect_proof_step_deps(&l.proof, &lemma_names, &mut deps);
        if let Some(expr) = &l.body_expr {
            collect_expr_call_deps(expr, &lemma_names, &mut deps);
        }
        // Self-calls are checked by K2 (termination); cross-lemma cycles by K6.
        deps.remove(&l.name);
        lemma_deps.insert(l.name.clone(), deps);
    }
    let mut cyclic_lemmas: BTreeSet<String> = BTreeSet::new();
    if let Some(cycle) = find_cycle(&lemma_deps) {
        for c in &cycle {
            cyclic_lemmas.insert(c.clone());
        }
        violations.push(KernelViolation::K6CircularLemmaDependency { cycle });
    }

    // Fail-closed: every K3/K4/K6/K7 violation MUST be recorded in TrustLedger.obligations & failures!
    for v in &violations {
        ledger.record_obligation(
            format!("proof_kernel::{}", spec.module_name),
            "proof-kernel",
            ObligationStatus::Failed,
            v.to_string(),
            None,
        );
        let ob = format!("proof_kernel::{}", spec.module_name);
        ledger.failures.push(FailureRecord {
            obligation: ob.clone(),
            owner: Some(spec.module_name.clone()),
            clause: Some(ob),
            path_id: None,
            phase: "proof-kernel".to_owned(),
            kind: v.failure_kind(),
            reason: v.to_string(),
            counterexample: None,
        });
    }

    // Build model map for equational unfolding.
    let mut models: BTreeMap<String, &ModelFnDecl> = BTreeMap::new();
    for m in &spec.models {
        models.insert(m.name.clone(), m);
    }
    for tc in &spec.trait_contracts {
        for m in &tc.models {
            models.insert(m.name.clone(), m);
        }
    }

    // Seed proved theorem table with declared `#axiom` statements (never bare names!).
    let mut proved_theorems: BTreeMap<String, ProvedTheorem> = BTreeMap::new();
    for ax in &spec.axioms {
        proved_theorems.insert(
            ax.name.clone(),
            ProvedTheorem {
                params: ax.params.iter().map(|(n, _)| n.clone()).collect(),
                requires: Vec::new(),
                ensures: vec![ax.prop.clone()],
            },
        );
    }

    // K1 + K2 + K8: Check every `#lemma` (ALL ensures clauses!).
    for lemma in &spec.lemmas {
        let contract_fp = fp_lemma_contract(lemma);
        if cyclic_lemmas.contains(&lemma.name) {
            lemma_summaries.insert(
                lemma.name.clone(),
                LemmaDepSummary {
                    contract_fp,
                    proved: false,
                    satisfies_strict: false,
                },
            );
            continue;
        }
        let owner_slice = compute_lemma_dependency_slice(lemma, spec, &lemma_summaries, pw);
        let goal_key = ProofGoalKey {
            owner_def: owner_slice.owner_def.clone(),
            program_point: "lemma".to_owned(),
            obligation_kind: "lemma".to_owned(),
            path_id: "summary".to_owned(),
            exit_phase: "kernel".to_owned(),
        };
        match check_single_lemma(
            lemma,
            &models,
            &proved_theorems,
            &owner_slice,
            pw,
            solver,
            strict,
            cache,
            stats,
        ) {
            Ok((rec, status)) => {
                let origin = rec.origin;
                let steps = rec.steps;
                proved_theorems.insert(
                    lemma.name.clone(),
                    ProvedTheorem {
                        params: lemma.params.iter().map(|(n, _)| n.clone()).collect(),
                        requires: lemma.requires.clone(),
                        ensures: lemma.ensures.clone(),
                    },
                );
                lemma_summaries.insert(
                    lemma.name.clone(),
                    LemmaDepSummary {
                        contract_fp,
                        proved: status.satisfies_unbounded(strict),
                        satisfies_strict: status.satisfies_strict(),
                    },
                );
                ledger.record_obligation(
                    rec.obligation.clone(),
                    "proof-kernel",
                    status,
                    format!("checked by {}", rec.engine),
                    None,
                );
                ledger.kernel_checked_lemmas.push(rec);
                observed_goals.push(ObservedProofGoal {
                    owner_def: owner_slice.owner_def,
                    goal_key,
                    contract_fp,
                    result_fp: goal_result_fp(status, status.satisfies_strict(), steps),
                    dependency_slice_fp: owner_slice.dependency_slice_fp,
                    deps: owner_slice.deps,
                    status,
                    origin,
                });
            }
            Err(v) => {
                lemma_summaries.insert(
                    lemma.name.clone(),
                    LemmaDepSummary {
                        contract_fp,
                        proved: false,
                        satisfies_strict: false,
                    },
                );
                ledger.record_obligation(
                    format!("lemma::{}", lemma.name),
                    "proof-kernel",
                    ObligationStatus::Failed,
                    v.to_string(),
                    None,
                );
                let ob = format!("lemma::{}", lemma.name);
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(lemma.name.clone()),
                    clause: Some(ob),
                    path_id: Some(goal_key.path_id.clone()),
                    phase: "proof-kernel".to_owned(),
                    kind: v.failure_kind(),
                    reason: v.to_string(),
                    counterexample: None,
                });
                observed_goals.push(ObservedProofGoal {
                    owner_def: owner_slice.owner_def,
                    goal_key,
                    contract_fp,
                    result_fp: goal_result_fp(ObligationStatus::Failed, false, 0),
                    dependency_slice_fp: owner_slice.dependency_slice_fp,
                    deps: owner_slice.deps,
                    status: ObligationStatus::Failed,
                    origin: ProofOrigin::Fresh,
                });
                violations.push(v);
            }
        }
    }

    // Check every `#law` (including Trait laws).
    for law in &spec.laws {
        let synthetic = LemmaDecl {
            name: format!("law::{}", law.name),
            generics: Vec::new(),
            params: law.params.clone(),
            return_ty: None,
            decreases: None,
            requires: Vec::new(),
            ensures: vec![law.prop.clone()],
            proof: if law.proof.is_empty() {
                vec![ProofStep::Smt]
            } else {
                law.proof.clone()
            },
            body_expr: None,
            is_public: law.is_public,
            origin: law.origin.clone(),
            span: law.span,
        };
        let contract_fp = fp_law_contract(law);
        let owner_slice = compute_law_dependency_slice(law, spec, &lemma_summaries, pw);
        let goal_key = ProofGoalKey {
            owner_def: owner_slice.owner_def.clone(),
            program_point: "law".to_owned(),
            obligation_kind: "law".to_owned(),
            path_id: "summary".to_owned(),
            exit_phase: "kernel".to_owned(),
        };
        match check_single_lemma(
            &synthetic,
            &models,
            &proved_theorems,
            &owner_slice,
            pw,
            solver,
            strict,
            cache,
            stats,
        ) {
            Ok((rec, status)) => {
                let origin = rec.origin;
                let steps = rec.steps;
                proved_theorems.insert(
                    law.name.clone(),
                    ProvedTheorem {
                        params: law.params.iter().map(|(n, _)| n.clone()).collect(),
                        requires: Vec::new(),
                        ensures: vec![law.prop.clone()],
                    },
                );
                lemma_summaries.insert(
                    law.name.clone(),
                    LemmaDepSummary {
                        contract_fp,
                        proved: status.satisfies_unbounded(strict),
                        satisfies_strict: status.satisfies_strict(),
                    },
                );
                ledger.record_obligation(
                    rec.obligation.clone(),
                    "trait-law",
                    status,
                    format!("checked by {}", rec.engine),
                    None,
                );
                ledger.kernel_checked_lemmas.push(rec);
                observed_goals.push(ObservedProofGoal {
                    owner_def: owner_slice.owner_def,
                    goal_key,
                    contract_fp,
                    result_fp: goal_result_fp(status, status.satisfies_strict(), steps),
                    dependency_slice_fp: owner_slice.dependency_slice_fp,
                    deps: owner_slice.deps,
                    status,
                    origin,
                });
            }
            Err(v) => {
                lemma_summaries.insert(
                    law.name.clone(),
                    LemmaDepSummary {
                        contract_fp,
                        proved: false,
                        satisfies_strict: false,
                    },
                );
                let law_ob = format!("lemma::{}", synthetic.name);
                ledger.record_obligation(
                    law_ob.clone(),
                    "trait-law",
                    ObligationStatus::Failed,
                    v.to_string(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: law_ob.clone(),
                    owner: Some(owner_slice.owner_def.clone()),
                    clause: Some(law_ob),
                    path_id: Some(goal_key.path_id.clone()),
                    phase: "trait-law".to_owned(),
                    kind: v.failure_kind(),
                    reason: v.to_string(),
                    counterexample: None,
                });
                observed_goals.push(ObservedProofGoal {
                    owner_def: owner_slice.owner_def,
                    goal_key,
                    contract_fp,
                    result_fp: goal_result_fp(ObligationStatus::Failed, false, 0),
                    dependency_slice_fp: owner_slice.dependency_slice_fp,
                    deps: owner_slice.deps,
                    status: ObligationStatus::Failed,
                    origin: ProofOrigin::Fresh,
                });
                violations.push(v);
            }
        }
    }

    // K1: Audit lemma references (`apply` / `rw`) inside function `#spec` `#proof` blocks and
    // standalone `#proof <target>` decls so deleting or revoking a consumed `#lemma` fails closed!
    let mut check_attached_proof_lemmas = |ledger: &mut TrustLedger,
                                           target_name: &str,
                                           steps: &[ProofStep]|
     -> bool {
        let mut ok = true;
        let mut referenced_lemmas = BTreeSet::new();
        let mut _expr_refs = BTreeSet::new();
        collect_proof_step_refs(steps, &mut referenced_lemmas, &mut _expr_refs);
        for dep in referenced_lemmas {
            if !proved_theorems.contains_key(&dep) {
                ok = false;
                let v = KernelViolation::K1UnconstructedProof {
                    name: target_name.to_owned(),
                    reason: format!(
                        "`#proof` on `{target_name}` references missing or unproved lemma `{dep}`"
                    ),
                };
                let ob = format!("proof_dep::{target_name}::{dep}");
                ledger.record_obligation(
                    ob.clone(),
                    "proof-kernel",
                    ObligationStatus::Failed,
                    v.to_string(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(target_name.to_owned()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "proof-kernel".to_owned(),
                    kind: v.failure_kind(),
                    reason: v.to_string(),
                    counterexample: None,
                });
                violations.push(v);
            }
        }
        ok
    };
    for sp in &spec.specs {
        let target_name = sp.target.join(".");
        for cl in &sp.clauses {
            if let FormalClause::ProofBlock(steps) = cl {
                check_attached_proof_lemmas(ledger, &target_name, steps);
            }
        }
    }
    for (idx, pf) in spec.proofs.iter().enumerate() {
        let target_name = pf.target.join(".");
        let mut pf_ok = check_attached_proof_lemmas(ledger, &target_name, &pf.steps);
        for cl in &pf.clauses {
            if let FormalClause::ProofBlock(steps) = cl {
                pf_ok &= check_attached_proof_lemmas(ledger, &target_name, steps);
            }
        }
        let pf_ob = format!("proof::{target_name}::{idx}");
        if pf_ok {
            ledger.resolve_preregistered(
                &pf_ob,
                "proof-kernel",
                ObligationStatus::ProvedKernel,
                format!("standalone `#proof {target_name}` #{idx} audited by K1 proof kernel"),
            );
        } else {
            ledger.record_obligation(
                pf_ob,
                "proof-kernel",
                ObligationStatus::Failed,
                format!(
                    "standalone `#proof {target_name}` #{idx} failed K1 lemma dependency check"
                ),
                None,
            );
        }
    }

    // Verify Trait contracts have concrete impl method coverage.
    for ib in &spec.impl_bindings {
        if let Some(tc) = spec
            .trait_contracts
            .iter()
            .find(|t| t.trait_name == ib.trait_name)
        {
            let ob = format!("trait_impl::{}::{}", ib.trait_name, ib.target_type);
            let mut missing_any = false;
            for req_model in &tc.models {
                if req_model.body.is_none() && !ib.models.iter().any(|m| m.name == req_model.name) {
                    missing_any = true;
                    let v = KernelViolation::K1UnconstructedProof {
                        name: format!("impl {} for {}", ib.trait_name, ib.target_type),
                        reason: format!(
                            "missing concrete `#model fn {}` required by trait `{}`",
                            req_model.name, tc.trait_name
                        ),
                    };
                    ledger.record_obligation(
                        ob.clone(),
                        "trait-contract",
                        ObligationStatus::Failed,
                        v.to_string(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(format!("{}::{}", ib.trait_name, ib.target_type)),
                        clause: Some(ob.clone()),
                        path_id: None,
                        phase: "trait-contract".to_owned(),
                        kind: v.failure_kind(),
                        reason: v.to_string(),
                        counterexample: None,
                    });
                    violations.push(v);
                }
            }
            if !missing_any {
                ledger.resolve_preregistered(
                    &ob,
                    "trait-contract",
                    ObligationStatus::ProvedKernel,
                    format!(
                        "all required `#model` definitions for `impl {} for {}` are present",
                        ib.trait_name, ib.target_type
                    ),
                );
            }
        }
    }

    (violations, lemma_summaries)
}

/// Verified statement of an already-checked lemma, law, axiom, or local `have` hypothesis.
#[derive(Clone, Debug)]
struct ProvedTheorem {
    params: Vec<String>,
    requires: Vec<FormalExpr>,
    ensures: Vec<FormalExpr>,
}

struct KernelStepState<'a> {
    owner_slice: &'a OwnerDependencySlice,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&'a dyn ProofReuseCache>,
    stats: &'a mut ProofReuseStats,
    step_count: usize,
    used_smt_alethe: bool,
    used_smt_trusted: bool,
    smt_total: usize,
    smt_replayed: usize,
}

#[allow(clippy::too_many_arguments)]
fn check_single_lemma(
    lemma: &LemmaDecl,
    models: &BTreeMap<String, &ModelFnDecl>,
    proved: &BTreeMap<String, ProvedTheorem>,
    owner_slice: &OwnerDependencySlice,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
) -> Result<(ProofRecord, ObligationStatus), KernelViolation> {
    // K2: Reject bare recursive body without termination proof (`#lemma impossible() -> Proof<False> { impossible() }`).
    if let Some(body) = &lemma.body_expr {
        let mut calls = BTreeSet::new();
        let all_names = BTreeSet::from([lemma.name.clone()]);
        collect_expr_call_deps(body, &all_names, &mut calls);
        if calls.contains(&lemma.name) {
            return Err(KernelViolation::K2NonTerminatingLemma {
                name: lemma.name.clone(),
                reason: "recursive self-call in lemma body lacks a verified structural induction or strictly decreasing measure".to_owned(),
            });
        }
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "direct expression body is not a valid proof constructor term".to_owned(),
        });
    }

    // K1: Reject missing ensures or missing proof derivation.
    if lemma.ensures.is_empty() {
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "lemma missing `ensures` goal".to_owned(),
        });
    }
    if lemma.proof.is_empty() {
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "lemma missing `#proof { ... }` derivation".to_owned(),
        });
    }

    // K2: Check if proof steps self-apply `lemma.name` directly (forbidden outside strict `ih`!).
    for step in &lemma.proof {
        if step_calls_self(step, &lemma.name) {
            return Err(KernelViolation::K2NonTerminatingLemma {
                name: lemma.name.clone(),
                reason: format!(
                    "direct self-application of `{}` is forbidden; use `induct <var>` with strict sub-term `ih`",
                    lemma.name
                ),
            });
        }
    }

    // Execute K8 proof-term checker on EVERY `ensures` clause (never silently drop `ensures[1..]`).
    let mut kstate = KernelStepState {
        owner_slice,
        pointer_width,
        solver,
        strict,
        cache,
        stats,
        step_count: 0,
        used_smt_alethe: false,
        used_smt_trusted: false,
        smt_total: 0,
        smt_replayed: 0,
    };
    for (goal_idx, goal) in lemma.ensures.iter().enumerate() {
        check_proof_steps(
            &lemma.name,
            &lemma.params,
            &lemma.requires,
            goal,
            &lemma.proof,
            models,
            proved,
            None,
            goal_idx,
            "root",
            &mut kstate,
        )?;
    }

    let (engine, status, proof_object_checked) = if kstate.used_smt_trusted {
        (
            format!("kernel+{}", solver.name()),
            ObligationStatus::ProvedSmtTrusted,
            false,
        )
    } else if kstate.used_smt_alethe {
        (
            "kernel+alethe".to_owned(),
            ObligationStatus::ProvedAlethe,
            true,
        )
    } else {
        (
            "zil-proof-kernel".to_owned(),
            ObligationStatus::ProvedKernel,
            true,
        )
    };
    let origin = if kstate.smt_total > 0 && kstate.smt_replayed == kstate.smt_total {
        ProofOrigin::Replayed
    } else {
        ProofOrigin::Fresh
    };

    Ok((
        ProofRecord {
            obligation: format!("lemma::{}", lemma.name),
            engine,
            steps: kstate.step_count.max(1),
            vacuity_checked: true,
            proof_object_checked,
            origin,
        },
        status,
    ))
}

/// Induction context carrying the strict structural sub-term IH `(var, head, tail)`.
#[derive(Clone, Debug)]
struct InductCtx {
    ind_var: String,
    tail_var: String,
    ih_goal: FormalExpr,
}

#[allow(clippy::too_many_arguments)]
fn check_proof_steps(
    lemma_name: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    goal: &FormalExpr,
    steps: &[ProofStep],
    models: &BTreeMap<String, &ModelFnDecl>,
    proved: &BTreeMap<String, ProvedTheorem>,
    ind_ctx: Option<&InductCtx>,
    goal_idx: usize,
    path_tag: &str,
    kstate: &mut KernelStepState<'_>,
) -> Result<(), KernelViolation> {
    if steps.is_empty() {
        return Err(KernelViolation::K8ProofStepFailed {
            lemma: lemma_name.to_owned(),
            reason: "empty proof branch does not discharge goal".to_owned(),
        });
    }

    let mut cur_goal = goal.clone();
    let mut local_hyps: Vec<FormalExpr> = requires.to_vec();
    let mut local_proved: BTreeMap<String, ProvedTheorem> = proved.clone();

    for (idx, step) in steps.iter().enumerate() {
        kstate.step_count += 1;
        let is_last = idx + 1 == steps.len();
        match step {
            ProofStep::Refl => {
                let norm = normalize_expr(&cur_goal, models, &BTreeMap::new(), None);
                if is_refl_eq(&norm) {
                    return Ok(());
                }
                return Err(KernelViolation::K8ProofStepFailed {
                    lemma: lemma_name.to_owned(),
                    reason: format!("`refl` failed: sides are not definitionally equal ({norm:?})"),
                });
            }
            ProofStep::Induct {
                var,
                base,
                step: ind_step,
            } => {
                if !params.iter().any(|(n, _)| n == var) {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`induct {var}` targets unknown parameter `{var}`"),
                    });
                }
                if base.is_empty() {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`induct {var}` missing base (`[]`) branch"),
                    });
                }
                if ind_step.is_empty() {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`induct {var}` missing inductive step (`cons`) branch"),
                    });
                }
                // 1. Base case: substitute `var -> []` (`EmptySeq`).
                let base_goal = subst_var(&cur_goal, var, &FormalExpr::EmptySeq);
                let base_hyps: Vec<FormalExpr> = local_hyps
                    .iter()
                    .map(|h| subst_var(h, var, &FormalExpr::EmptySeq))
                    .collect();
                let base_path = format!("{path_tag}/induct_{idx}_base");
                check_proof_steps(
                    lemma_name,
                    params,
                    &base_hyps,
                    &base_goal,
                    base,
                    models,
                    &local_proved,
                    None,
                    goal_idx,
                    &base_path,
                    kstate,
                )?;

                // 2. Step case: substitute `var -> [head] ++ tail`, granting strict sub-term IH on `tail`!
                let head_var = "head".to_owned();
                let tail_var = "tail".to_owned();
                let cons_expr = FormalExpr::Binary {
                    op: FormalBinOp::Concat,
                    lhs: Box::new(FormalExpr::ListLit(vec![FormalExpr::Ident(
                        head_var.clone(),
                    )])),
                    rhs: Box::new(FormalExpr::Ident(tail_var.clone())),
                };
                let step_goal = subst_var(&cur_goal, var, &cons_expr);
                let step_hyps: Vec<FormalExpr> = local_hyps
                    .iter()
                    .map(|h| subst_var(h, var, &cons_expr))
                    .collect();
                let ih_goal = subst_var(&cur_goal, var, &FormalExpr::Ident(tail_var.clone()));
                let ctx = InductCtx {
                    ind_var: var.clone(),
                    tail_var,
                    ih_goal,
                };
                let step_path = format!("{path_tag}/induct_{idx}_step");
                check_proof_steps(
                    lemma_name,
                    params,
                    &step_hyps,
                    &step_goal,
                    ind_step,
                    models,
                    &local_proved,
                    Some(&ctx),
                    goal_idx,
                    &step_path,
                    kstate,
                )?;
                return Ok(());
            }
            ProofStep::Cases { expr, branches } => {
                let mut saw_true = false;
                let mut saw_false = false;
                for (label, branch_steps) in branches {
                    let assume_val = match label.as_str() {
                        "true" => {
                            saw_true = true;
                            true
                        }
                        "false" => {
                            saw_false = true;
                            false
                        }
                        _ => {
                            return Err(KernelViolation::K8ProofStepFailed {
                                lemma: lemma_name.to_owned(),
                                reason: format!(
                                    "unsupported boolean case label `{label}` (expected `true`/`false`)"
                                ),
                            });
                        }
                    };
                    let mut assumptions = BTreeMap::new();
                    assumptions.insert(expr_key(expr), assume_val);
                    let reduced = normalize_expr(&cur_goal, models, &assumptions, ind_ctx);
                    let case_path = format!("{path_tag}/cases_{idx}_{label}");
                    check_proof_steps(
                        lemma_name,
                        params,
                        &local_hyps,
                        &reduced,
                        branch_steps,
                        models,
                        &local_proved,
                        ind_ctx,
                        goal_idx,
                        &case_path,
                        kstate,
                    )?;
                }
                if !(saw_true && saw_false) {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason:
                            "non-exhaustive `cases`: both `true` and `false` branches are required"
                                .to_owned(),
                    });
                }
                return Ok(());
            }
            ProofStep::UseIh { args } => {
                let Some(ctx) = ind_ctx else {
                    return Err(KernelViolation::K2NonTerminatingLemma {
                        name: lemma_name.to_owned(),
                        reason: "`ih` used outside an `induct` step branch".to_owned(),
                    });
                };
                // K2 strict sub-term check: if explicit args are passed, the induction
                // argument MUST be `tail` (never the original `ind_var`!).
                if let Some(first_arg) = args.first()
                    && matches!(first_arg, FormalExpr::Ident(n) if n == &ctx.ind_var)
                {
                    return Err(KernelViolation::K2NonTerminatingLemma {
                        name: lemma_name.to_owned(),
                        reason: format!(
                            "induction hypothesis applied to non-decreasing `{}` instead of strict sub-term `{}`",
                            ctx.ind_var, ctx.tail_var
                        ),
                    });
                }
                let norm = normalize_expr(&cur_goal, models, &BTreeMap::new(), Some(ctx));
                if is_refl_eq(&norm) {
                    return Ok(());
                }
                let unfolded_ih = InductCtx {
                    ind_var: ctx.ind_var.clone(),
                    tail_var: ctx.tail_var.clone(),
                    ih_goal: unfold_non_recursive_models(&ctx.ih_goal, models),
                };
                let unfolded = normalize_expr(
                    &unfold_non_recursive_models(&norm, models),
                    models,
                    &BTreeMap::new(),
                    Some(&unfolded_ih),
                );
                if is_refl_eq(&unfolded) {
                    return Ok(());
                }
                return Err(KernelViolation::K8ProofStepFailed {
                    lemma: lemma_name.to_owned(),
                    reason: format!(
                        "`ih` did not close equality after rewriting with strict sub-term IH ({norm:?})"
                    ),
                });
            }
            ProofStep::Apply { lemma, args } => {
                let Some(thm) = local_proved.get(lemma) else {
                    return Err(KernelViolation::K1UnconstructedProof {
                        name: lemma_name.to_owned(),
                        reason: format!("proof references unproved or unknown lemma `{lemma}`"),
                    });
                };
                if args.len() != thm.params.len() {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`apply {lemma}` arity mismatch: expected {} argument(s), got {}",
                            thm.params.len(),
                            args.len()
                        ),
                    });
                }
                // Instantiate theorem preconditions & postconditions with simultaneous substitution.
                for req in &thm.requires {
                    let inst_req = subst_many(req, &thm.params, args);
                    let req_norm = normalize_expr(&inst_req, models, &BTreeMap::new(), ind_ctx);
                    let req_ok = is_refl_eq(&req_norm)
                        || local_hyps
                            .iter()
                            .any(|h| exprs_equiv(h, &inst_req, models, ind_ctx));
                    if !req_ok {
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: format!(
                                "`apply {lemma}` failed: instantiated precondition `{inst_req:?}` is not satisfied"
                            ),
                        });
                    }
                }
                let matched = thm.ensures.iter().any(|ens| {
                    let inst_ens = subst_many(ens, &thm.params, args);
                    exprs_equiv(&inst_ens, &cur_goal, models, ind_ctx)
                });
                if !matched {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`apply {lemma}` failed: instantiated theorem statement does not entail goal `{cur_goal:?}`"
                        ),
                    });
                }
                return Ok(());
            }
            ProofStep::Rw { lemma, reverse } => {
                let Some(thm) = local_proved.get(lemma) else {
                    return Err(KernelViolation::K1UnconstructedProof {
                        name: lemma_name.to_owned(),
                        reason: format!("`rw` references unproved or unknown lemma `{lemma}`"),
                    });
                };
                if !thm.requires.is_empty() {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`rw {lemma}` cannot use conditional lemma with preconditions"
                        ),
                    });
                }
                let eq_rule = thm.ensures.iter().find_map(|e| match e {
                    FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs,
                        rhs,
                    } => Some(if *reverse {
                        (rhs.as_ref(), lhs.as_ref())
                    } else {
                        (lhs.as_ref(), rhs.as_ref())
                    }),
                    _ => None,
                });
                let Some((pat, rep)) = eq_rule else {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`rw {lemma}` requires an equational (`==`) theorem"),
                    });
                };
                let rewritten = rewrite_with_pattern(&cur_goal, &thm.params, pat, rep);
                if rewritten == cur_goal {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`rw {lemma}` did not match any subexpression in goal `{cur_goal:?}`"
                        ),
                    });
                }
                cur_goal = rewritten;
                if is_last
                    && is_refl_eq(&normalize_expr(
                        &cur_goal,
                        models,
                        &BTreeMap::new(),
                        ind_ctx,
                    ))
                {
                    return Ok(());
                }
            }
            ProofStep::Smt => {
                let vc = build_lemma_smt_vc(
                    lemma_name,
                    params,
                    &local_hyps,
                    &cur_goal,
                    models,
                    kstate.pointer_width,
                );
                let gkey = ProofGoalKey {
                    owner_def: kstate.owner_slice.owner_def.clone(),
                    program_point: format!("ensures_{goal_idx}::step_{idx}"),
                    obligation_kind: "lemma_smt".to_owned(),
                    path_id: path_tag.to_owned(),
                    exit_phase: "kernel".to_owned(),
                };
                let (res, origin) = check_vc_with_cache(
                    &vc,
                    &gkey,
                    kstate.owner_slice.dependency_slice_fp,
                    kstate.pointer_width,
                    kstate.solver,
                    kstate.strict,
                    kstate.cache,
                    Some(kstate.stats),
                );
                kstate.smt_total += 1;
                if origin == ProofOrigin::Replayed {
                    kstate.smt_replayed += 1;
                }
                if !res.is_proved(kstate.strict) {
                    let fkind = res.failure_kind();
                    if !fkind.is_genuine_property_rejection() {
                        return Err(KernelViolation::SmtBackendFailed {
                            lemma: lemma_name.to_owned(),
                            kind: fkind,
                            reason: res.error.unwrap_or_else(|| {
                                format!(
                                    "SMT backend did not discharge step (status={:?}, vacuity={:?})",
                                    res.conclusion, res.vacuity
                                )
                            }),
                        });
                    }
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: res.error.unwrap_or_else(|| {
                            format!(
                                "SMT refutation failed (status={:?}, vacuity={:?})",
                                res.conclusion, res.vacuity
                            )
                        }),
                    });
                }
                if res.alethe_report.is_some() {
                    kstate.used_smt_alethe = true;
                } else {
                    kstate.used_smt_trusted = true;
                }
                return Ok(());
            }
            ProofStep::Calc(chain) => {
                if chain.len() < 2 {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: "`calc` requires at least 2 expressions".to_owned(),
                    });
                }
                let norm_goal = normalize_expr(&cur_goal, models, &BTreeMap::new(), ind_ctx);
                let FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: goal_lhs,
                    rhs: goal_rhs,
                } = &norm_goal
                else {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`calc` requires an equality goal, got `{norm_goal:?}`"),
                    });
                };
                let first_norm = normalize_expr(&chain[0], models, &BTreeMap::new(), ind_ctx);
                let last_norm = normalize_expr(
                    chain.last().expect("len >= 2"),
                    models,
                    &BTreeMap::new(),
                    ind_ctx,
                );
                if first_norm != *goal_lhs.as_ref() || last_norm != *goal_rhs.as_ref() {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`calc` chain endpoints ({first_norm:?} == {last_norm:?}) do not match goal ({goal_lhs:?} == {goal_rhs:?})"
                        ),
                    });
                }
                for (pair_idx, pair) in chain.windows(2).enumerate() {
                    let eq = FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs: Box::new(pair[0].clone()),
                        rhs: Box::new(pair[1].clone()),
                    };
                    if is_refl_eq(&normalize_expr(&eq, models, &BTreeMap::new(), ind_ctx)) {
                        continue;
                    }
                    let vc = build_lemma_smt_vc(
                        lemma_name,
                        params,
                        &local_hyps,
                        &eq,
                        models,
                        kstate.pointer_width,
                    );
                    let gkey = ProofGoalKey {
                        owner_def: kstate.owner_slice.owner_def.clone(),
                        program_point: format!("ensures_{goal_idx}::step_{idx}::calc_{pair_idx}"),
                        obligation_kind: "lemma_calc".to_owned(),
                        path_id: path_tag.to_owned(),
                        exit_phase: "kernel".to_owned(),
                    };
                    let (res, origin) = check_vc_with_cache(
                        &vc,
                        &gkey,
                        kstate.owner_slice.dependency_slice_fp,
                        kstate.pointer_width,
                        kstate.solver,
                        kstate.strict,
                        kstate.cache,
                        Some(kstate.stats),
                    );
                    kstate.smt_total += 1;
                    if origin == ProofOrigin::Replayed {
                        kstate.smt_replayed += 1;
                    }
                    if !res.is_proved(kstate.strict) {
                        let fkind = res.failure_kind();
                        if !fkind.is_genuine_property_rejection() {
                            return Err(KernelViolation::SmtBackendFailed {
                                lemma: lemma_name.to_owned(),
                                kind: fkind,
                                reason: res.error.unwrap_or_else(|| {
                                    format!(
                                        "SMT backend did not discharge `calc` step (status={:?}, vacuity={:?})",
                                        res.conclusion, res.vacuity
                                    )
                                }),
                            });
                        }
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: "adjacent step in `calc` chain is not valid".to_owned(),
                        });
                    }
                    if res.alethe_report.is_some() {
                        kstate.used_smt_alethe = true;
                    } else {
                        kstate.used_smt_trusted = true;
                    }
                }
                return Ok(());
            }
            ProofStep::Have { name, prop, by } => {
                let have_path = format!("{path_tag}/have_{idx}_{name}");
                check_proof_steps(
                    lemma_name,
                    params,
                    &local_hyps,
                    prop,
                    by,
                    models,
                    &local_proved,
                    ind_ctx,
                    goal_idx,
                    &have_path,
                    kstate,
                )?;
                local_hyps.push(prop.clone());
                if !name.is_empty() {
                    local_proved.insert(
                        name.clone(),
                        ProvedTheorem {
                            params: Vec::new(),
                            requires: Vec::new(),
                            ensures: vec![prop.clone()],
                        },
                    );
                }
            }
            ProofStep::Assert(e) => {
                if !is_refl_eq(&normalize_expr(e, models, &BTreeMap::new(), ind_ctx)) {
                    let vc = build_lemma_smt_vc(
                        lemma_name,
                        params,
                        &local_hyps,
                        e,
                        models,
                        kstate.pointer_width,
                    );
                    let gkey = ProofGoalKey {
                        owner_def: kstate.owner_slice.owner_def.clone(),
                        program_point: format!("ensures_{goal_idx}::step_{idx}::assert"),
                        obligation_kind: "lemma_assert".to_owned(),
                        path_id: path_tag.to_owned(),
                        exit_phase: "kernel".to_owned(),
                    };
                    let (res, origin) = check_vc_with_cache(
                        &vc,
                        &gkey,
                        kstate.owner_slice.dependency_slice_fp,
                        kstate.pointer_width,
                        kstate.solver,
                        kstate.strict,
                        kstate.cache,
                        Some(kstate.stats),
                    );
                    kstate.smt_total += 1;
                    if origin == ProofOrigin::Replayed {
                        kstate.smt_replayed += 1;
                    }
                    if !res.is_proved(kstate.strict) {
                        let fkind = res.failure_kind();
                        if !fkind.is_genuine_property_rejection() {
                            return Err(KernelViolation::SmtBackendFailed {
                                lemma: lemma_name.to_owned(),
                                kind: fkind,
                                reason: res.error.unwrap_or_else(|| {
                                    format!(
                                        "SMT backend did not discharge `assert` step (status={:?}, vacuity={:?})",
                                        res.conclusion, res.vacuity
                                    )
                                }),
                            });
                        }
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: "proof `assert` failed SMT verification".to_owned(),
                        });
                    }
                    if res.alethe_report.is_some() {
                        kstate.used_smt_alethe = true;
                    } else {
                        kstate.used_smt_trusted = true;
                    }
                }
                local_hyps.push(e.clone());
            }
            ProofStep::Consume(_) => {}
        }
    }
    Err(KernelViolation::K8ProofStepFailed {
        lemma: lemma_name.to_owned(),
        reason: "proof steps did not conclude goal".to_owned(),
    })
}

fn subst_many(expr: &FormalExpr, params: &[String], args: &[FormalExpr]) -> FormalExpr {
    let mut map = BTreeMap::new();
    for (p, a) in params.iter().zip(args.iter()) {
        map.insert(p.clone(), a.clone());
    }
    subst_simultaneous(expr, &map)
}

fn exprs_equiv(
    a: &FormalExpr,
    b: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    ind_ctx: Option<&InductCtx>,
) -> bool {
    let na = normalize_expr(a, models, &BTreeMap::new(), ind_ctx);
    let nb = normalize_expr(b, models, &BTreeMap::new(), ind_ctx);
    if na == nb {
        return true;
    }
    if let (
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: al,
            rhs: ar,
        },
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: bl,
            rhs: br,
        },
    ) = (&na, &nb)
        && al == br
        && ar == bl
    {
        return true;
    }
    false
}

fn match_pattern(
    pat: &FormalExpr,
    target: &FormalExpr,
    pat_vars: &BTreeSet<&str>,
    bindings: &mut BTreeMap<String, FormalExpr>,
) -> bool {
    if let FormalExpr::Ident(name) = pat
        && pat_vars.contains(name.as_str())
    {
        if let Some(prev) = bindings.get(name) {
            return prev == target;
        }
        bindings.insert(name.clone(), target.clone());
        return true;
    }
    match (pat, target) {
        (FormalExpr::Bool(a), FormalExpr::Bool(b)) => a == b,
        (FormalExpr::Int(a), FormalExpr::Int(b)) => a == b,
        (FormalExpr::Str(a), FormalExpr::Str(b)) => a == b,
        (FormalExpr::Ident(a), FormalExpr::Ident(b)) => a == b,
        (FormalExpr::EmptySeq, FormalExpr::EmptySeq) => true,
        (FormalExpr::Unary { op: op1, expr: e1 }, FormalExpr::Unary { op: op2, expr: e2 }) => {
            op1 == op2 && match_pattern(e1, e2, pat_vars, bindings)
        }
        (
            FormalExpr::Binary {
                op: op1,
                lhs: l1,
                rhs: r1,
            },
            FormalExpr::Binary {
                op: op2,
                lhs: l2,
                rhs: r2,
            },
        ) => {
            op1 == op2
                && match_pattern(l1, l2, pat_vars, bindings)
                && match_pattern(r1, r2, pat_vars, bindings)
        }
        (
            FormalExpr::Call {
                callee: c1,
                args: a1,
            },
            FormalExpr::Call {
                callee: c2,
                args: a2,
            },
        ) => {
            c1 == c2
                && a1.len() == a2.len()
                && a1
                    .iter()
                    .zip(a2)
                    .all(|(x, y)| match_pattern(x, y, pat_vars, bindings))
        }
        (
            FormalExpr::MethodCall {
                receiver: r1,
                method: m1,
                args: a1,
            },
            FormalExpr::MethodCall {
                receiver: r2,
                method: m2,
                args: a2,
            },
        ) => {
            m1 == m2
                && a1.len() == a2.len()
                && match_pattern(r1, r2, pat_vars, bindings)
                && a1
                    .iter()
                    .zip(a2)
                    .all(|(x, y)| match_pattern(x, y, pat_vars, bindings))
        }
        (FormalExpr::Field { base: b1, name: n1 }, FormalExpr::Field { base: b2, name: n2 }) => {
            n1 == n2 && match_pattern(b1, b2, pat_vars, bindings)
        }
        (FormalExpr::Deref(a), FormalExpr::Deref(b)) => match_pattern(a, b, pat_vars, bindings),
        (FormalExpr::ListLit(a), FormalExpr::ListLit(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| match_pattern(x, y, pat_vars, bindings))
        }
        _ => false,
    }
}

fn rewrite_with_pattern(
    expr: &FormalExpr,
    params: &[String],
    pat: &FormalExpr,
    rep: &FormalExpr,
) -> FormalExpr {
    let pat_vars: BTreeSet<&str> = params.iter().map(String::as_str).collect();
    let mut bindings = BTreeMap::new();
    if match_pattern(pat, expr, &pat_vars, &mut bindings) {
        let bound_params: Vec<String> = bindings.keys().cloned().collect();
        let bound_args: Vec<FormalExpr> = bindings.values().cloned().collect();
        return subst_many(rep, &bound_params, &bound_args);
    }
    match expr {
        FormalExpr::Unary { op, expr: inner } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(rewrite_with_pattern(inner, params, pat, rep)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(rewrite_with_pattern(lhs, params, pat, rep)),
            rhs: Box::new(rewrite_with_pattern(rhs, params, pat, rep)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(rewrite_with_pattern(cond, params, pat, rep)),
            then_br: Box::new(rewrite_with_pattern(then_br, params, pat, rep)),
            else_br: Box::new(rewrite_with_pattern(else_br, params, pat, rep)),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| rewrite_with_pattern(a, params, pat, rep))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(rewrite_with_pattern(receiver, params, pat, rep)),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| rewrite_with_pattern(a, params, pat, rep))
                .collect(),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| rewrite_with_pattern(x, params, pat, rep))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn expr_has_lambda(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Lambda { .. } => true,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Quant { body: expr, .. } => expr_has_lambda(expr),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => expr_has_lambda(lhs) || expr_has_lambda(rhs),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => expr_has_lambda(cond) || expr_has_lambda(then_br) || expr_has_lambda(else_br),
        FormalExpr::Slice { base, start, end } => {
            expr_has_lambda(base)
                || start.as_deref().is_some_and(expr_has_lambda)
                || end.as_deref().is_some_and(expr_has_lambda)
        }
        FormalExpr::Call { args, .. } | FormalExpr::ListLit(args) => {
            args.iter().any(expr_has_lambda)
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            expr_has_lambda(receiver) || args.iter().any(expr_has_lambda)
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::EmptySeq
        | FormalExpr::Ident(_) => false,
    }
}

fn unfold_smt_models(e: &FormalExpr, models: &BTreeMap<String, &ModelFnDecl>) -> FormalExpr {
    let smt_models: BTreeMap<String, &ModelFnDecl> = models
        .iter()
        .filter(|(_, m)| m.body.as_ref().is_some_and(|b| !expr_has_lambda(b)))
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    if smt_models.is_empty() {
        return e.clone();
    }
    let mut cur = e.clone();
    for _ in 0..8 {
        let next = unfold_non_recursive_models(&cur, &smt_models);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn build_lemma_smt_vc(
    name: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    goal: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    pointer_width: u32,
) -> SmtVc {
    let pw = normalize_pointer_width(pointer_width);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut param_map: BTreeMap<String, String> = BTreeMap::new();
    let mut uses_seq = false;
    for (p, ty) in params {
        let smt_ty = if ty.starts_with("Seq<") {
            uses_seq = true;
            "(Seq Int)"
        } else if ty == "bool" {
            "Bool"
        } else {
            "Int"
        };
        let sym = env.alloc_sym(smt_ty, p.clone());
        param_map.insert(p.clone(), sym);
    }
    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut encode_in_lemma = |e: &FormalExpr| -> String {
        let unfolded = unfold_smt_models(e, models);
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir: None,
            extra: &param_map,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        ctx.lower_and_emit(&unfolded)
            .unwrap_or_else(|_| "__unsupported_formal_expr".to_owned())
    };
    let concl = encode_in_lemma(goal);
    let hyps: Vec<String> = requires.iter().map(&mut encode_in_lemma).collect();
    let uses_quant = concl.contains("(forall ")
        || concl.contains("(exists ")
        || hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("(exists "));
    if concl.contains("seq.")
        || hyps.iter().any(|h| h.contains("seq."))
        || env.declared.values().any(|s| s.contains("Seq"))
    {
        uses_seq = true;
    }
    let logic = if uses_quant {
        "ALL"
    } else if uses_seq {
        "QF_SLIA"
    } else {
        "QF_LIA"
    };
    SmtVc {
        name: name.to_owned(),
        logic: logic.to_owned(),
        declarations: env.declarations(),
        hypotheses: hyps,
        conclusion: concl,
        allow_vacuous: false,
    }
}

// ---- Equational Normalizer for Structural Sequence Induction ----------------

fn collect_all_vars(e: &FormalExpr, out: &mut BTreeSet<String>) {
    match e {
        FormalExpr::Ident(id) => {
            out.insert(id.clone());
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr) => collect_all_vars(expr, out),
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_all_vars(lhs, out);
            collect_all_vars(rhs, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_all_vars(cond, out);
            collect_all_vars(then_br, out);
            collect_all_vars(else_br, out);
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_all_vars(x, out);
            }
        }
        FormalExpr::Field { base, .. } => collect_all_vars(base, out),
        FormalExpr::Index { base, index } => {
            collect_all_vars(base, out);
            collect_all_vars(index, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_all_vars(base, out);
            if let Some(s) = start {
                collect_all_vars(s, out);
            }
            if let Some(en) = end {
                collect_all_vars(en, out);
            }
        }
        FormalExpr::Call { args, .. } => {
            for a in args {
                collect_all_vars(a, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_all_vars(receiver, out);
            for a in args {
                collect_all_vars(a, out);
            }
        }
        FormalExpr::Lambda { params, body } => {
            for p in params {
                out.insert(p.clone());
            }
            collect_all_vars(body, out);
        }
        FormalExpr::Quant { var, body, .. } => {
            out.insert(var.clone());
            collect_all_vars(body, out);
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {}
    }
}

fn collect_free_vars(e: &FormalExpr, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match e {
        FormalExpr::Ident(id) => {
            if !bound.contains(id) {
                out.insert(id.clone());
            }
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr) => collect_free_vars(expr, bound, out),
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_free_vars(lhs, bound, out);
            collect_free_vars(rhs, bound, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_free_vars(cond, bound, out);
            collect_free_vars(then_br, bound, out);
            collect_free_vars(else_br, bound, out);
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_free_vars(x, bound, out);
            }
        }
        FormalExpr::Field { base, .. } => collect_free_vars(base, bound, out),
        FormalExpr::Index { base, index } => {
            collect_free_vars(base, bound, out);
            collect_free_vars(index, bound, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_free_vars(base, bound, out);
            if let Some(s) = start {
                collect_free_vars(s, bound, out);
            }
            if let Some(en) = end {
                collect_free_vars(en, bound, out);
            }
        }
        FormalExpr::Call { args, .. } => {
            for a in args {
                collect_free_vars(a, bound, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_free_vars(receiver, bound, out);
            for a in args {
                collect_free_vars(a, bound, out);
            }
        }
        FormalExpr::Lambda { params, body } => {
            let mut inner = bound.clone();
            for p in params {
                inner.insert(p.clone());
            }
            collect_free_vars(body, &inner, out);
        }
        FormalExpr::Quant { var, body, .. } => {
            let mut inner = bound.clone();
            inner.insert(var.clone());
            collect_free_vars(body, &inner, out);
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {}
    }
}

fn fresh_binder_name(base: &str, avoid: &BTreeSet<String>) -> String {
    let mut idx = 0usize;
    loop {
        let cand = format!("__alpha_{base}_{idx}");
        if !avoid.contains(&cand) {
            return cand;
        }
        idx += 1;
    }
}

/// Simultaneous, capture-avoiding substitution over all `FormalExpr` forms.
/// Substituting `{a -> [1] ++ b, b -> []}` into `a` yields `[1] ++ b` (NEVER `[1] ++ []`),
/// and binders in `Lambda`/`Quant` are alpha-renamed whenever they would capture a free
/// variable of any active replacement expression.
fn subst_simultaneous(e: &FormalExpr, env: &BTreeMap<String, FormalExpr>) -> FormalExpr {
    if env.is_empty() {
        return e.clone();
    }
    match e {
        FormalExpr::Ident(id) => env.get(id).cloned().unwrap_or_else(|| e.clone()),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_simultaneous(expr, env)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_simultaneous(lhs, env)),
            rhs: Box::new(subst_simultaneous(rhs, env)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_simultaneous(cond, env)),
            then_br: Box::new(subst_simultaneous(then_br, env)),
            else_br: Box::new(subst_simultaneous(else_br, env)),
        },
        FormalExpr::ListLit(xs) => {
            FormalExpr::ListLit(xs.iter().map(|x| subst_simultaneous(x, env)).collect())
        }
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_simultaneous(base, env)),
            name: name.clone(),
        },
        FormalExpr::Deref(base) => FormalExpr::Deref(Box::new(subst_simultaneous(base, env))),
        FormalExpr::Old(inner) => FormalExpr::Old(Box::new(subst_simultaneous(inner, env))),
        FormalExpr::Final(inner) => FormalExpr::Final(Box::new(subst_simultaneous(inner, env))),
        FormalExpr::Contribution(inner) => {
            FormalExpr::Contribution(Box::new(subst_simultaneous(inner, env)))
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_simultaneous(base, env)),
            index: Box::new(subst_simultaneous(index, env)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_simultaneous(base, env)),
            start: start.as_ref().map(|s| Box::new(subst_simultaneous(s, env))),
            end: end.as_ref().map(|en| Box::new(subst_simultaneous(en, env))),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args.iter().map(|a| subst_simultaneous(a, env)).collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_simultaneous(receiver, env)),
            method: method.clone(),
            args: args.iter().map(|a| subst_simultaneous(a, env)).collect(),
        },
        FormalExpr::Lambda { params, body } => {
            // Restrict env to variables free in the lambda (remove shadowed params).
            let mut sub_env = env.clone();
            for p in params {
                sub_env.remove(p);
            }
            if sub_env.is_empty() {
                return e.clone();
            }
            let mut body_free = BTreeSet::new();
            let bound: BTreeSet<String> = params.iter().cloned().collect();
            collect_free_vars(body, &bound, &mut body_free);
            sub_env.retain(|k, _| body_free.contains(k));
            if sub_env.is_empty() {
                return e.clone();
            }
            let mut repl_free = BTreeSet::new();
            let empty_bound = BTreeSet::new();
            for v in sub_env.values() {
                collect_free_vars(v, &empty_bound, &mut repl_free);
            }
            let mut avoid = repl_free.clone();
            collect_all_vars(body, &mut avoid);
            for p in params {
                avoid.insert(p.clone());
            }
            let mut new_params = Vec::with_capacity(params.len());
            for p in params {
                if repl_free.contains(p) {
                    let fresh = fresh_binder_name(p, &avoid);
                    avoid.insert(fresh.clone());
                    sub_env.insert(p.clone(), FormalExpr::Ident(fresh.clone()));
                    new_params.push(fresh);
                } else {
                    new_params.push(p.clone());
                }
            }
            FormalExpr::Lambda {
                params: new_params,
                body: Box::new(subst_simultaneous(body, &sub_env)),
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let mut sub_env = env.clone();
            sub_env.remove(var);
            if sub_env.is_empty() {
                return e.clone();
            }
            let mut body_free = BTreeSet::new();
            let mut bound = BTreeSet::new();
            bound.insert(var.clone());
            collect_free_vars(body, &bound, &mut body_free);
            sub_env.retain(|k, _| body_free.contains(k));
            if sub_env.is_empty() {
                return e.clone();
            }
            let mut repl_free = BTreeSet::new();
            let empty_bound = BTreeSet::new();
            for v in sub_env.values() {
                collect_free_vars(v, &empty_bound, &mut repl_free);
            }
            let new_var = if repl_free.contains(var) {
                let mut avoid = repl_free;
                collect_all_vars(body, &mut avoid);
                avoid.insert(var.clone());
                let fresh = fresh_binder_name(var, &avoid);
                sub_env.insert(var.clone(), FormalExpr::Ident(fresh.clone()));
                fresh
            } else {
                var.clone()
            };
            FormalExpr::Quant {
                kind: *kind,
                var: new_var,
                ty: ty.clone(),
                body: Box::new(subst_simultaneous(body, &sub_env)),
            }
        }
        other => other.clone(),
    }
}

fn subst_var(e: &FormalExpr, target: &str, replacement: &FormalExpr) -> FormalExpr {
    let mut env = BTreeMap::new();
    env.insert(target.to_owned(), replacement.clone());
    subst_simultaneous(e, &env)
}

fn expr_key(e: &FormalExpr) -> String {
    format!("{e:?}")
}

/// Normalizes sequence/filter/map/concat/model expressions under:
/// - `[] ++ y = y`, `x ++ [] = x`, `(a ++ b) ++ c = a ++ (b ++ c)`
/// - `[].filter(p) = []`, `[].map(f) = []`
/// - `([h] ++ t).filter(p) = (if p(h) { [h] } else { [] }) ++ t.filter(p)`
/// - `([h] ++ t).map(f) = [f(h)] ++ t.map(f)`
/// - `(x ++ y).map(f) = x.map(f) ++ y.map(f)`
/// - `#model fn` unfolding (bounded depth)
/// - Strict sub-term IH rewrite when `ind_ctx` is active!
fn normalize_expr(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    bool_assumptions: &BTreeMap<String, bool>,
    ind_ctx: Option<&InductCtx>,
) -> FormalExpr {
    let mut cur = e.clone();
    for _ in 0..16 {
        let next = normalize_once(&cur, models, bool_assumptions, ind_ctx);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn expr_mentions_call(e: &FormalExpr, target: &str) -> bool {
    match e {
        FormalExpr::Call { callee, args } => {
            callee == target || args.iter().any(|a| expr_mentions_call(a, target))
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            expr_mentions_call(receiver, target)
                || args.iter().any(|a| expr_mentions_call(a, target))
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            expr_mentions_call(lhs, target) || expr_mentions_call(rhs, target)
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => expr_mentions_call(expr, target),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_mentions_call(cond, target)
                || expr_mentions_call(then_br, target)
                || expr_mentions_call(else_br, target)
        }
        FormalExpr::ListLit(xs) => xs.iter().any(|x| expr_mentions_call(x, target)),
        FormalExpr::Index { base, index } => {
            expr_mentions_call(base, target) || expr_mentions_call(index, target)
        }
        FormalExpr::Slice { base, start, end } => {
            expr_mentions_call(base, target)
                || start
                    .as_ref()
                    .is_some_and(|s| expr_mentions_call(s, target))
                || end
                    .as_ref()
                    .is_some_and(|en| expr_mentions_call(en, target))
        }
        _ => false,
    }
}

/// Unfolds strictly non-recursive `#model fn` calls via simultaneous capture-avoiding
/// substitution so definitional abbreviations (`f(b) == body[x := b]`) close `ih`/`refl`.
fn unfold_non_recursive_models(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
) -> FormalExpr {
    match e {
        FormalExpr::Call { callee, args } => {
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| unfold_non_recursive_models(a, models))
                .collect();
            if let Some(md) = models.get(callee)
                && let Some(body) = &md.body
                && md.params.len() == nargs.len()
                && !expr_mentions_call(body, callee)
            {
                let mut env = BTreeMap::new();
                for ((pname, _), aval) in md.params.iter().zip(&nargs) {
                    env.insert(pname.clone(), aval.clone());
                }
                return subst_simultaneous(body, &env);
            }
            FormalExpr::Call {
                callee: callee.clone(),
                args: nargs,
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(unfold_non_recursive_models(lhs, models)),
            rhs: Box::new(unfold_non_recursive_models(rhs, models)),
        },
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(unfold_non_recursive_models(expr, models)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(unfold_non_recursive_models(cond, models)),
            then_br: Box::new(unfold_non_recursive_models(then_br, models)),
            else_br: Box::new(unfold_non_recursive_models(else_br, models)),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(unfold_non_recursive_models(receiver, models)),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| unfold_non_recursive_models(a, models))
                .collect(),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| unfold_non_recursive_models(x, models))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn normalize_once(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    bool_assumptions: &BTreeMap<String, bool>,
    ind_ctx: Option<&InductCtx>,
) -> FormalExpr {
    // Check boolean case assumption directly.
    if let Some(&b) = bool_assumptions.get(&expr_key(e)) {
        return FormalExpr::Bool(b);
    }
    // Check strict sub-term IH rewrite `ih_lhs -> ih_rhs`.
    if let Some(ctx) = ind_ctx
        && let FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: ih_l,
            rhs: ih_r,
        } = &ctx.ih_goal
        && e == ih_l.as_ref()
    {
        return ih_r.as_ref().clone();
    }

    match e {
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = normalize_once(lhs, models, bool_assumptions, ind_ctx);
            let r = normalize_once(rhs, models, bool_assumptions, ind_ctx);
            if *op == FormalBinOp::Concat {
                if l == FormalExpr::EmptySeq {
                    return r;
                }
                if r == FormalExpr::EmptySeq {
                    return l;
                }
                // Right-associate `(a ++ b) ++ c -> a ++ (b ++ c)` for canonical comparison!
                if let FormalExpr::Binary {
                    op: FormalBinOp::Concat,
                    lhs: a,
                    rhs: b,
                } = l
                {
                    return FormalExpr::Binary {
                        op: FormalBinOp::Concat,
                        lhs: a,
                        rhs: Box::new(FormalExpr::Binary {
                            op: FormalBinOp::Concat,
                            lhs: b,
                            rhs: Box::new(r),
                        }),
                    };
                }
            }
            FormalExpr::Binary {
                op: *op,
                lhs: Box::new(l),
                rhs: Box::new(r),
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = normalize_once(cond, models, bool_assumptions, ind_ctx);
            match c {
                FormalExpr::Bool(true) => {
                    normalize_once(then_br, models, bool_assumptions, ind_ctx)
                }
                FormalExpr::Bool(false) => {
                    normalize_once(else_br, models, bool_assumptions, ind_ctx)
                }
                _ => FormalExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(normalize_once(then_br, models, bool_assumptions, ind_ctx)),
                    else_br: Box::new(normalize_once(else_br, models, bool_assumptions, ind_ctx)),
                },
            }
        }
        FormalExpr::Call { callee, args } => {
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| normalize_once(a, models, bool_assumptions, ind_ctx))
                .collect();
            // Unfold `#model fn` ONLY when its first argument is concrete (`[]` or `[h] ++ t`)
            // so `wanted(tail ++ b, q)` stays folded and matches the strict sub-term IH!
            if let Some(md) = models.get(callee)
                && let Some(body) = &md.body
                && md.params.len() == nargs.len()
            {
                let should_unfold = nargs.first().is_some_and(|a0| {
                    matches!(a0, FormalExpr::EmptySeq | FormalExpr::ListLit(_))
                        || matches!(
                            a0,
                            FormalExpr::Binary {
                                op: FormalBinOp::Concat,
                                lhs,
                                ..
                            } if matches!(lhs.as_ref(), FormalExpr::ListLit(_))
                        )
                });
                if should_unfold {
                    let mut env = BTreeMap::new();
                    for ((pname, _), aval) in md.params.iter().zip(&nargs) {
                        env.insert(pname.clone(), aval.clone());
                    }
                    return subst_simultaneous(body, &env);
                }
            }
            FormalExpr::Call {
                callee: callee.clone(),
                args: nargs,
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let recv = normalize_once(receiver, models, bool_assumptions, ind_ctx);
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| normalize_once(a, models, bool_assumptions, ind_ctx))
                .collect();
            match method.as_str() {
                "filter" if nargs.len() == 1 => {
                    if recv == FormalExpr::EmptySeq {
                        return FormalExpr::EmptySeq;
                    }
                    if let FormalExpr::ListLit(elems) = &recv
                        && elems.len() == 1
                        && let FormalExpr::Lambda { params, body } = &nargs[0]
                        && params.len() == 1
                    {
                        let cond = subst_var(body, &params[0], &elems[0]);
                        return FormalExpr::If {
                            cond: Box::new(cond),
                            then_br: Box::new(recv),
                            else_br: Box::new(FormalExpr::EmptySeq),
                        };
                    }
                    if let FormalExpr::Binary {
                        op: FormalBinOp::Concat,
                        lhs,
                        rhs,
                    } = &recv
                        && matches!(lhs.as_ref(), FormalExpr::ListLit(_))
                    {
                        // `([h] ++ rest).filter(p) = [h].filter(p) ++ rest.filter(p)`
                        return FormalExpr::Binary {
                            op: FormalBinOp::Concat,
                            lhs: Box::new(FormalExpr::MethodCall {
                                receiver: lhs.clone(),
                                method: "filter".to_owned(),
                                args: nargs.clone(),
                            }),
                            rhs: Box::new(FormalExpr::MethodCall {
                                receiver: rhs.clone(),
                                method: "filter".to_owned(),
                                args: nargs,
                            }),
                        };
                    }
                }
                "map" if nargs.len() == 1 => {
                    if recv == FormalExpr::EmptySeq {
                        return FormalExpr::EmptySeq;
                    }
                    if let FormalExpr::ListLit(elems) = &recv
                        && elems.len() == 1
                        && let FormalExpr::Lambda { params, body } = &nargs[0]
                        && params.len() == 1
                    {
                        let mapped = subst_var(body, &params[0], &elems[0]);
                        return FormalExpr::ListLit(vec![mapped]);
                    }
                    if let FormalExpr::Binary {
                        op: FormalBinOp::Concat,
                        lhs,
                        rhs,
                    } = &recv
                    {
                        return FormalExpr::Binary {
                            op: FormalBinOp::Concat,
                            lhs: Box::new(FormalExpr::MethodCall {
                                receiver: lhs.clone(),
                                method: "map".to_owned(),
                                args: nargs.clone(),
                            }),
                            rhs: Box::new(FormalExpr::MethodCall {
                                receiver: rhs.clone(),
                                method: "map".to_owned(),
                                args: nargs,
                            }),
                        };
                    }
                    // Also fold `t.filter(...).map(...)` back into `wanted(t, q)` if a model matches!
                    if let FormalExpr::MethodCall {
                        receiver: inner_recv,
                        method: inner_m,
                        args: inner_args,
                    } = &recv
                        && inner_m == "filter"
                    {
                        for (mname, md) in models {
                            if let Some(FormalExpr::MethodCall {
                                receiver: m_recv,
                                method: m_m,
                                args: m_map_args,
                            }) = &md.body
                                && m_m == "map"
                                && m_map_args == &nargs
                                && let FormalExpr::MethodCall {
                                    method: m_fm,
                                    args: m_fargs,
                                    ..
                                } = m_recv.as_ref()
                                && m_fm == "filter"
                                && m_fargs.len() == inner_args.len()
                            {
                                // Extract extra model args (e.g. `q`) from `inner_args` if 2-param model.
                                if md.params.len() == 2
                                    && let Some(FormalExpr::Lambda { body: ibody, .. }) =
                                        inner_args.first()
                                    && let FormalExpr::Call { args: cargs, .. } = ibody.as_ref()
                                    && cargs.len() == 2
                                {
                                    return FormalExpr::Call {
                                        callee: mname.clone(),
                                        args: vec![inner_recv.as_ref().clone(), cargs[1].clone()],
                                    };
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            FormalExpr::MethodCall {
                receiver: Box::new(recv),
                method: method.clone(),
                args: nargs,
            }
        }
        FormalExpr::Unary { op, expr } => {
            let inner = normalize_once(expr, models, bool_assumptions, ind_ctx);
            if *op == FormalUnOp::Not
                && let FormalExpr::Bool(b) = inner
            {
                return FormalExpr::Bool(!b);
            }
            FormalExpr::Unary {
                op: *op,
                expr: Box::new(inner),
            }
        }
        other => other.clone(),
    }
}

fn is_refl_eq(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Bool(true) => true,
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs,
            rhs,
        } => lhs == rhs,
        _ => false,
    }
}

fn mentions_ident(text: &str, ident: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok == ident)
}

fn collect_proof_step_deps(
    steps: &[ProofStep],
    known: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
    for s in steps {
        match s {
            ProofStep::Apply { lemma, .. } | ProofStep::Rw { lemma, .. } => {
                if known.contains(lemma) {
                    out.insert(lemma.clone());
                }
            }
            ProofStep::Induct { base, step, .. } => {
                collect_proof_step_deps(base, known, out);
                collect_proof_step_deps(step, known, out);
            }
            ProofStep::Cases { branches, .. } => {
                for (_, bs) in branches {
                    collect_proof_step_deps(bs, known, out);
                }
            }
            ProofStep::Have { by, .. } => collect_proof_step_deps(by, known, out),
            _ => {}
        }
    }
}

fn collect_expr_call_deps(expr: &FormalExpr, known: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match expr {
        FormalExpr::Call { callee, args } => {
            if known.contains(callee) {
                out.insert(callee.clone());
            }
            for a in args {
                collect_expr_call_deps(a, known, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_expr_call_deps(receiver, known, out);
            for a in args {
                collect_expr_call_deps(a, known, out);
            }
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_expr_call_deps(lhs, known, out);
            collect_expr_call_deps(rhs, known, out);
        }
        FormalExpr::Unary { expr, .. } => collect_expr_call_deps(expr, known, out),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_expr_call_deps(cond, known, out);
            collect_expr_call_deps(then_br, known, out);
            collect_expr_call_deps(else_br, known, out);
        }
        _ => {}
    }
}

fn step_calls_self(step: &ProofStep, self_name: &str) -> bool {
    match step {
        ProofStep::Apply { lemma, .. } | ProofStep::Rw { lemma, .. } => lemma == self_name,
        ProofStep::Induct { base, step, .. } => {
            base.iter().any(|s| step_calls_self(s, self_name))
                || step.iter().any(|s| step_calls_self(s, self_name))
        }
        ProofStep::Cases { branches, .. } => branches
            .iter()
            .any(|(_, bs)| bs.iter().any(|s| step_calls_self(s, self_name))),
        ProofStep::Have { by, .. } => by.iter().any(|s| step_calls_self(s, self_name)),
        _ => false,
    }
}

fn find_cycle(graph: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    fn dfs<'a>(
        node: &'a str,
        graph: &'a BTreeMap<String, BTreeSet<String>>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(node, 1);
        stack.push(node.to_owned());
        if let Some(neighbors) = graph.get(node) {
            for nb in neighbors {
                match state.get(nb.as_str()).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|x| x == nb).unwrap_or(0);
                        let mut cyc = stack[start..].to_vec();
                        cyc.push(nb.clone());
                        return Some(cyc);
                    }
                    0 => {
                        if let Some(cyc) = dfs(nb, graph, state, stack) {
                            return Some(cyc);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node, 2);
        None
    }
    for node in graph.keys() {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0
            && let Some(cyc) = dfs(node, graph, &mut state, &mut stack)
        {
            return Some(cyc);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn run_kernel(src: &str) -> (Vec<KernelViolation>, TrustLedger) {
        let su = SourceUnit::new(FileId(1), ModuleId(1), "kernel_test.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "parse failed: {:?}", parsed.diagnostics);
        let spec = crate::spec_ir::lower_spec_module("kernel_test", &parsed.module, &[])
            .expect("lower spec");
        let mut ledger = TrustLedger::default();
        let v = check_proof_kernel(&spec, None, SmtSolver::Z3, false, &mut ledger);
        (v, ledger)
    }

    #[test]
    fn cannot_prove_false_using_unrelated_lemma_or_rw_or_calc_or_second_ensures() {
        // Soundness counterexample: `apply identity(x)` MUST NOT prove `ensures false`!
        let bad_apply = r#"
#lemma identity(x: i64) {
    ensures x == x
    #proof { refl }
}
#lemma unrelated(x: i64) {
    ensures false
    #proof { apply identity(x) }
}
"#;
        let (v, l) = run_kernel(bad_apply);
        assert!(
            !v.is_empty() && !l.is_clean(),
            "apply identity(x) must NOT prove false"
        );

        // Multi-ensures: second `ensures false` MUST NOT be dropped!
        let bad_multi = r#"
#lemma two_goals(x: i64) {
    ensures x == x
    ensures false
    #proof { refl }
}
"#;
        let (v, l) = run_kernel(bad_multi);
        assert!(
            !v.is_empty() && !l.is_clean(),
            "second ensures false must be rejected"
        );

        // `calc` whose endpoints do not match the goal MUST be rejected!
        let bad_calc = r#"
#lemma bad_calc_goal(x: i64, y: i64) {
    ensures x == y
    #proof {
        calc { x == x }
    }
}
"#;
        let (v, l) = run_kernel(bad_calc);
        assert!(
            !v.is_empty() && !l.is_clean(),
            "calc with mismatched endpoints must be rejected"
        );

        // Valid `apply` matching instantiated theorem statement MUST pass!
        let good_apply = r#"
#lemma identity(x: i64) {
    ensures x == x
    #proof { refl }
}
#lemma apply_ok(y: i64) {
    ensures y == y
    #proof { apply identity(y) }
}
"#;
        let (v, l) = run_kernel(good_apply);
        assert!(
            v.is_empty() && l.is_clean(),
            "valid apply must succeed: {v:?}"
        );
    }

    #[test]
    fn simultaneous_capture_avoiding_substitution_rejects_false_theorem() {
        // Soundness counterexample: sequential substitution turned `keep([1] ++ b, [])` into `[1] ++ [] == [1]`!
        let bad_capture = r#"
#model fn keep(a: Seq<i64>, b: Seq<i64>) -> Seq<i64> {
    a
}
#lemma wrong(b: Seq<i64>) {
    ensures keep([1] ++ b, []) == [1]
    #proof { refl }
}
"#;
        let (v1, l1) = run_kernel(bad_capture);
        assert!(
            !v1.is_empty() && !l1.is_clean(),
            "capture counterexample `keep([1] ++ b, []) == [1]` MUST be rejected!"
        );

        // Alpha-renaming formal parameter `b -> spare` must yield the EXACT same rejection!
        let bad_renamed = bad_capture.replace("b: Seq<i64>) ->", "spare: Seq<i64>) ->");
        let (v2, l2) = run_kernel(&bad_renamed);
        assert!(
            !v2.is_empty() && !l2.is_clean(),
            "alpha-renamed `keep` must also reject false theorem"
        );

        // True theorem `keep([1] ++ b, []) == [1] ++ b` must pass identically under both param names!
        let good_orig = r#"
#model fn keep(a: Seq<i64>, b: Seq<i64>) -> Seq<i64> {
    a
}
#lemma ok(b: Seq<i64>) {
    ensures keep([1] ++ b, []) == [1] ++ b
    #proof { refl }
}
"#;
        let good_renamed = good_orig.replace("b: Seq<i64>) ->", "spare: Seq<i64>) ->");
        let (vg1, lg1) = run_kernel(good_orig);
        let (vg2, lg2) = run_kernel(&good_renamed);
        assert!(
            vg1.is_empty() && lg1.is_clean(),
            "good_orig failed: {vg1:?}"
        );
        assert!(
            vg2.is_empty() && lg2.is_clean(),
            "good_renamed failed: {vg2:?}"
        );
    }
}
