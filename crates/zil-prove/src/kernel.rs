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

use crate::domain::{
    DomainEnv, conjoin_domain, domain_env_for_models, domain_of_definition,
    int_width_from_type_name, is_trivially_true, param_range_domain, requires_domain_obligations,
};
use crate::expr::{
    FloatWidth, IntWidth, LogicExpr, LogicTy, callee_short_name, is_call_arg_ty_compat,
    logic_ty_from_ir, logic_ty_from_ir_with_subst, resolve_formal_ty,
    resolve_formal_ty_with_generics, unify_if_branch_tys, unify_list_elem_tys,
};
use crate::ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationStatus, ProofRecord, TrustLedger,
};
use crate::reuse::{
    LemmaDepSummary, ObservedProofGoal, OwnerDependencySlice, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, collect_proof_step_refs, compute_law_dependency_slice,
    compute_lemma_dependency_slice, fp_law_contract, fp_lemma_contract, goal_result_fp,
    normalize_pointer_width,
};
use crate::smt::{SmtSolver, SmtVc, check_vc, check_vc_with_cache};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_ir::body::Module as IrModule;
use zil_syntax::formal::{
    FormalBinOp, FormalClause, FormalExpr, FormalInt, FormalQuant, FormalUnOp, LawDecl, LemmaDecl,
    ModelFnDecl, ProofStep,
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
    K2IllegalRecursiveModel {
        models: Vec<String>,
        reason: String,
    },
    K2IllegalModelBody {
        model: String,
        reason: String,
    },
    K2DomainViolation {
        lemma: String,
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
    K8PropertyRefuted {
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
            Self::K2IllegalRecursiveModel { .. }
            | Self::K2IllegalModelBody { .. }
            | Self::K2DomainViolation { .. } => FailureKind::SpecOrInputError,
            Self::K8ProofStepFailed { .. } => FailureKind::ProofCheckRejected,
            Self::K8PropertyRefuted { .. } => FailureKind::KernelViolation,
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
            KernelViolation::K2IllegalRecursiveModel { models, reason } => {
                write!(
                    f,
                    "[F4] illegal recursive `#model` definition(s) [{}]: {reason}",
                    models.join(", ")
                )
            }
            KernelViolation::K2IllegalModelBody { model, reason } => {
                write!(f, "[F4] illegal `#model` body `{model}`: {reason}")
            }
            KernelViolation::K2DomainViolation { lemma, reason } => {
                write!(
                    f,
                    "[K2-Domain] domain of definition violation in `{lemma}`: {reason}"
                )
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
                write!(f, "[K8] proof step could not discharge `{lemma}`: {reason}")
            }
            KernelViolation::K8PropertyRefuted { lemma, reason } => {
                write!(f, "[K8] property refuted for `{lemma}`: {reason}")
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

    let ir_mod = verified.map(VerifiedModule::module);

    // Fail-closed: every K3/K4/K7 violation MUST be recorded in TrustLedger.obligations & failures!
    for v in &violations {
        let ob = format!("proof_kernel::{}", spec.module_name);
        ledger.record_obligation(
            ob.clone(),
            "proof-kernel",
            ObligationStatus::Failed,
            v.to_string(),
            None,
        );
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

    // F4: `#model` Body Binding/Type/Domain & Recursive Legality Checker (Item 15 & §6.1).
    // Invoked BEFORE any `#model` definition equation is registered, unfolded, or used!
    let (illegal_models, verified_recursive_models, model_domains, model_violations) =
        check_model_recursion_legality_full(spec, ir_mod, solver, strict, pw);
    let mut model_failure_info: BTreeMap<String, (FailureKind, String)> = BTreeMap::new();
    for mv in model_violations {
        let bad_models: Vec<String> = match &mv {
            KernelViolation::K2IllegalRecursiveModel { models, .. } => models.clone(),
            KernelViolation::K2IllegalModelBody { model, .. } => vec![model.clone()],
            _ => Vec::new(),
        };
        let mv_kind = mv.failure_kind();
        let mv_reason = mv.to_string();
        for mname in &bad_models {
            model_failure_info
                .entry(mname.clone())
                .or_insert_with(|| (mv_kind, mv_reason.clone()));
            let ob = format!("model_wf::{mname}");
            ledger.record_obligation(
                ob.clone(),
                "model-wf",
                ObligationStatus::Failed,
                mv_reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(mname.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "model-wf".to_owned(),
                kind: mv_kind,
                reason: mv_reason.clone(),
                counterexample: None,
            });
        }
        violations.push(mv);
    }

    // P0-4: Emit canonical `model::*` legality obligations for EVERY `#model fn`
    // (top-level, trait, and impl) using the exact shared obligation ID contract.
    let mut record_model_obligation = |m: &ModelFnDecl, model_ob_id: String| {
        if illegal_models.contains(&m.name) || model_failure_info.contains_key(&m.name) {
            let (kind, reason) = model_failure_info.get(&m.name).cloned().unwrap_or_else(|| {
                (
                    FailureKind::SpecOrInputError,
                    format!(
                        "[F4] `#model {}` failed legality, totality, or type-domain checks",
                        m.name
                    ),
                )
            });
            ledger.record_obligation(
                model_ob_id.clone(),
                "model-wf",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: model_ob_id.clone(),
                owner: Some(m.name.clone()),
                clause: Some(model_ob_id),
                path_id: None,
                phase: "model-wf".to_owned(),
                kind,
                reason,
                counterexample: None,
            });
        } else {
            ledger.record_obligation(
                model_ob_id.clone(),
                "model-wf",
                ObligationStatus::ProvedKernel,
                format!(
                    "model `{}` passed legality, totality, and type-domain checks",
                    m.name
                ),
                None,
            );
            ledger.kernel_checked_lemmas.push(ProofRecord {
                obligation: model_ob_id,
                engine: "zil-kernel-model-legality".to_owned(),
                steps: 1,
                vacuity_checked: true,
                proof_object_checked: true,
                origin: ProofOrigin::Fresh,
            });
        }
    };
    for m in &spec.models {
        record_model_obligation(m, format!("model::{}", m.name));
    }
    for tc in &spec.trait_contracts {
        for m in &tc.models {
            record_model_obligation(m, format!("model::trait::{}::{}", tc.trait_name, m.name));
        }
    }
    for ib in &spec.impl_bindings {
        for m in &ib.models {
            record_model_obligation(
                m,
                format!(
                    "model::impl::{}::{}::{}",
                    ib.trait_name, ib.target_type, m.name
                ),
            );
        }
    }

    // Build valid model map EXCLUDING every unverified/illegal recursive `#model`!
    let mut models: BTreeMap<String, &ModelFnDecl> = BTreeMap::new();
    for m in &spec.models {
        if !illegal_models.contains(&m.name) {
            models.insert(m.name.clone(), m);
        }
    }
    for tc in &spec.trait_contracts {
        for m in &tc.models {
            if !illegal_models.contains(&m.name) {
                models.insert(m.name.clone(), m);
            }
        }
    }
    for ib in &spec.impl_bindings {
        for m in &ib.models {
            if !illegal_models.contains(&m.name) {
                models.insert(m.name.clone(), m);
            }
        }
    }

    // Seed proved theorem table with declared `#axiom` statements (never bare names!),
    // recording each axiom's own name in `used_assumptions` for transitive taint tracking (§7.1).
    let mut proved_theorems: BTreeMap<String, ProvedTheorem> = BTreeMap::new();
    for ax in &spec.axioms {
        let mut used_assumptions = BTreeSet::new();
        used_assumptions.insert(ax.name.clone());
        proved_theorems.insert(
            ax.name.clone(),
            ProvedTheorem {
                params: ax.params.iter().map(|(n, _)| n.clone()).collect(),
                requires: Vec::new(),
                ensures: vec![ax.prop.clone()],
                used_assumptions,
            },
        );
    }

    // K6: Unified Tarjan SCC & topological ordering over BOTH `#lemma` AND `#law`!
    enum TheoremItem<'a> {
        Lemma(&'a LemmaDecl),
        Law(&'a LawDecl),
    }
    let mut theorem_nodes: Vec<String> = Vec::new();
    let mut theorem_map: BTreeMap<String, TheoremItem<'_>> = BTreeMap::new();
    let mut all_theorem_names: BTreeSet<String> = BTreeSet::new();
    for l in &spec.lemmas {
        if all_theorem_names.insert(l.name.clone()) {
            theorem_nodes.push(l.name.clone());
            theorem_map.insert(l.name.clone(), TheoremItem::Lemma(l));
        }
    }
    for law in &spec.laws {
        if all_theorem_names.insert(law.name.clone()) {
            theorem_nodes.push(law.name.clone());
            theorem_map.insert(law.name.clone(), TheoremItem::Law(law));
        }
    }

    let mut theorem_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for name in &theorem_nodes {
        let mut deps = BTreeSet::new();
        match &theorem_map[name] {
            TheoremItem::Lemma(l) => {
                collect_proof_step_deps(&l.proof, &all_theorem_names, &mut deps);
                if let Some(expr) = &l.body_expr {
                    collect_expr_call_deps(expr, &all_theorem_names, &mut deps);
                }
            }
            TheoremItem::Law(law) => {
                collect_proof_step_deps(&law.proof, &all_theorem_names, &mut deps);
            }
        }
        theorem_deps.insert(name.clone(), deps);
    }

    // Tarjan's SCC returns components in reverse topological order (dependencies BEFORE dependents).
    let sccs = tarjan_sccs(&theorem_nodes, &theorem_deps);

    let synth_law_lemma = |law: &LawDecl| -> LemmaDecl {
        LemmaDecl {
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
        }
    };

    for scc in sccs {
        let cyclic = is_cyclic_scc(&scc, &theorem_deps);
        if !cyclic {
            let name = &scc[0];
            match &theorem_map[name] {
                TheoremItem::Lemma(lemma) => {
                    let contract_fp = fp_lemma_contract(lemma);
                    let owner_slice =
                        compute_lemma_dependency_slice(lemma, spec, &lemma_summaries, pw);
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
                        &illegal_models,
                        &verified_recursive_models,
                        &model_domains,
                        &proved_theorems,
                        None,
                        ir_mod,
                        &owner_slice,
                        pw,
                        solver,
                        strict,
                        cache,
                        stats,
                    ) {
                        Ok((rec, status, used_assumptions)) => {
                            let origin = rec.origin;
                            let steps = rec.steps;
                            proved_theorems.insert(
                                lemma.name.clone(),
                                ProvedTheorem {
                                    params: lemma.params.iter().map(|(n, _)| n.clone()).collect(),
                                    requires: lemma.requires.clone(),
                                    ensures: lemma.ensures.clone(),
                                    used_assumptions: used_assumptions.clone(),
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
                            for ax in &used_assumptions {
                                ledger.mark_obligation_assumption(&rec.obligation, ax.clone());
                            }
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
                            let ob = format!("lemma::{}", lemma.name);
                            let fkind = v.failure_kind();
                            let ob_status = if fkind.is_incomplete_failure() {
                                ObligationStatus::Unknown
                            } else {
                                ObligationStatus::Failed
                            };
                            ledger.record_obligation(
                                ob.clone(),
                                "proof-kernel",
                                ob_status,
                                v.to_string(),
                                None,
                            );
                            ledger.failures.push(FailureRecord {
                                obligation: ob.clone(),
                                owner: Some(lemma.name.clone()),
                                clause: Some(ob),
                                path_id: Some(goal_key.path_id.clone()),
                                phase: "proof-kernel".to_owned(),
                                kind: fkind,
                                reason: v.to_string(),
                                counterexample: None,
                            });
                            observed_goals.push(ObservedProofGoal {
                                owner_def: owner_slice.owner_def,
                                goal_key,
                                contract_fp,
                                result_fp: goal_result_fp(ob_status, false, 0),
                                dependency_slice_fp: owner_slice.dependency_slice_fp,
                                deps: owner_slice.deps,
                                status: ob_status,
                                origin: if ob_status == ObligationStatus::Unknown {
                                    ProofOrigin::Uncovered
                                } else {
                                    ProofOrigin::Fresh
                                },
                            });
                            violations.push(v);
                        }
                    }
                }
                TheoremItem::Law(law) => {
                    let synthetic = synth_law_lemma(law);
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
                        &illegal_models,
                        &verified_recursive_models,
                        &model_domains,
                        &proved_theorems,
                        None,
                        ir_mod,
                        &owner_slice,
                        pw,
                        solver,
                        strict,
                        cache,
                        stats,
                    ) {
                        Ok((rec, status, used_assumptions)) => {
                            let origin = rec.origin;
                            let steps = rec.steps;
                            proved_theorems.insert(
                                law.name.clone(),
                                ProvedTheorem {
                                    params: law.params.iter().map(|(n, _)| n.clone()).collect(),
                                    requires: Vec::new(),
                                    ensures: vec![law.prop.clone()],
                                    used_assumptions: used_assumptions.clone(),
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
                            for ax in &used_assumptions {
                                ledger.mark_obligation_assumption(&rec.obligation, ax.clone());
                            }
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
                            let fkind = v.failure_kind();
                            let ob_status = if fkind.is_incomplete_failure() {
                                ObligationStatus::Unknown
                            } else {
                                ObligationStatus::Failed
                            };
                            ledger.record_obligation(
                                law_ob.clone(),
                                "trait-law",
                                ob_status,
                                v.to_string(),
                                None,
                            );
                            ledger.failures.push(FailureRecord {
                                obligation: law_ob.clone(),
                                owner: Some(owner_slice.owner_def.clone()),
                                clause: Some(law_ob),
                                path_id: Some(goal_key.path_id.clone()),
                                phase: "trait-law".to_owned(),
                                kind: fkind,
                                reason: v.to_string(),
                                counterexample: None,
                            });
                            observed_goals.push(ObservedProofGoal {
                                owner_def: owner_slice.owner_def,
                                goal_key,
                                contract_fp,
                                result_fp: goal_result_fp(ob_status, false, 0),
                                dependency_slice_fp: owner_slice.dependency_slice_fp,
                                deps: owner_slice.deps,
                                status: ob_status,
                                origin: if ob_status == ObligationStatus::Unknown {
                                    ProofOrigin::Uncovered
                                } else {
                                    ProofOrigin::Fresh
                                },
                            });
                            violations.push(v);
                        }
                    }
                }
            }
            continue;
        }

        // Cyclic SCC (`scc.len() > 1` or self-loop): ONLY permit kernel-verified well-founded
        // induction when EVERY member is a `#lemma` with an explicit `decreases` measure!
        let all_wf_inductive_lemmas = scc.iter().all(|n| {
            matches!(
                theorem_map.get(n),
                Some(TheoremItem::Lemma(l))
                    if l.decreases.is_some() && l.body_expr.is_none() && !l.proof.is_empty()
            )
        });

        if all_wf_inductive_lemmas {
            let mut scc_members: BTreeMap<String, SccLemmaSpec> = BTreeMap::new();
            for n in &scc {
                if let Some(TheoremItem::Lemma(l)) = theorem_map.get(n) {
                    scc_members.insert(
                        l.name.clone(),
                        SccLemmaSpec {
                            params: l.params.iter().map(|(p, _)| p.clone()).collect(),
                            requires: l.requires.clone(),
                            ensures: l.ensures.clone(),
                            decreases: l.decreases.clone().expect("checked is_some"),
                        },
                    );
                }
            }

            let mut scc_results = Vec::new();
            let mut scc_failed = false;
            let mut scc_only_incomplete = true;
            for n in &scc {
                let TheoremItem::Lemma(lemma) = theorem_map[n] else {
                    unreachable!()
                };
                let contract_fp = fp_lemma_contract(lemma);
                let owner_slice = compute_lemma_dependency_slice(lemma, spec, &lemma_summaries, pw);
                let goal_key = ProofGoalKey {
                    owner_def: owner_slice.owner_def.clone(),
                    program_point: "lemma".to_owned(),
                    obligation_kind: "lemma".to_owned(),
                    path_id: "summary".to_owned(),
                    exit_phase: "kernel".to_owned(),
                };
                let scc_ctx = SccInductCtx {
                    caller_name: lemma.name.clone(),
                    caller_decreases: lemma.decreases.clone().expect("checked is_some"),
                    members: &scc_members,
                };
                match check_single_lemma(
                    lemma,
                    &models,
                    &illegal_models,
                    &verified_recursive_models,
                    &model_domains,
                    &proved_theorems,
                    Some(&scc_ctx),
                    ir_mod,
                    &owner_slice,
                    pw,
                    solver,
                    strict,
                    cache,
                    stats,
                ) {
                    Ok((rec, status, used_assumptions)) => {
                        scc_results.push((
                            lemma,
                            contract_fp,
                            owner_slice,
                            goal_key,
                            rec,
                            status,
                            used_assumptions,
                        ));
                    }
                    Err(v) => {
                        scc_failed = true;
                        let fkind = v.failure_kind();
                        if !fkind.is_incomplete_failure() {
                            scc_only_incomplete = false;
                        }
                        let ob_status = if fkind.is_incomplete_failure() {
                            ObligationStatus::Unknown
                        } else {
                            ObligationStatus::Failed
                        };
                        lemma_summaries.insert(
                            lemma.name.clone(),
                            LemmaDepSummary {
                                contract_fp,
                                proved: false,
                                satisfies_strict: false,
                            },
                        );
                        let ob = format!("lemma::{}", lemma.name);
                        ledger.record_obligation(
                            ob.clone(),
                            "proof-kernel",
                            ob_status,
                            v.to_string(),
                            None,
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: ob.clone(),
                            owner: Some(lemma.name.clone()),
                            clause: Some(ob),
                            path_id: Some(goal_key.path_id.clone()),
                            phase: "proof-kernel".to_owned(),
                            kind: fkind,
                            reason: v.to_string(),
                            counterexample: None,
                        });
                        observed_goals.push(ObservedProofGoal {
                            owner_def: owner_slice.owner_def,
                            goal_key,
                            contract_fp,
                            result_fp: goal_result_fp(ob_status, false, 0),
                            dependency_slice_fp: owner_slice.dependency_slice_fp,
                            deps: owner_slice.deps,
                            status: ob_status,
                            origin: if ob_status == ObligationStatus::Unknown {
                                ProofOrigin::Uncovered
                            } else {
                                ProofOrigin::Fresh
                            },
                        });
                        violations.push(v);
                    }
                }
            }

            if scc_failed {
                // Soundness: if ANY member of a mutually recursive SCC failed, reject ALL members!
                let sib_status = if scc_only_incomplete {
                    ObligationStatus::Unknown
                } else {
                    ObligationStatus::Failed
                };
                let sib_kind = if scc_only_incomplete {
                    FailureKind::ProofCheckRejected
                } else {
                    FailureKind::KernelViolation
                };
                for (lemma, contract_fp, owner_slice, goal_key, _, _, _) in scc_results {
                    lemma_summaries.insert(
                        lemma.name.clone(),
                        LemmaDepSummary {
                            contract_fp,
                            proved: false,
                            satisfies_strict: false,
                        },
                    );
                    let ob = format!("lemma::{}", lemma.name);
                    let reason = format!(
                        "[K6] mutually inductive SCC containing `{}` failed verification",
                        lemma.name
                    );
                    ledger.record_obligation(
                        ob.clone(),
                        "proof-kernel",
                        sib_status,
                        reason.clone(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(lemma.name.clone()),
                        clause: Some(ob),
                        path_id: Some(goal_key.path_id.clone()),
                        phase: "proof-kernel".to_owned(),
                        kind: sib_kind,
                        reason,
                        counterexample: None,
                    });
                    observed_goals.push(ObservedProofGoal {
                        owner_def: owner_slice.owner_def,
                        goal_key,
                        contract_fp,
                        result_fp: goal_result_fp(sib_status, false, 0),
                        dependency_slice_fp: owner_slice.dependency_slice_fp,
                        deps: owner_slice.deps,
                        status: sib_status,
                        origin: if sib_status == ObligationStatus::Unknown {
                            ProofOrigin::Uncovered
                        } else {
                            ProofOrigin::Fresh
                        },
                    });
                }
            } else {
                // Union transitive assumptions across the entire mutually recursive SCC!
                let mut scc_assumptions: BTreeSet<String> = BTreeSet::new();
                for (_, _, _, _, _, _, ua) in &scc_results {
                    scc_assumptions.extend(ua.iter().cloned());
                }
                for (lemma, contract_fp, owner_slice, goal_key, rec, status, _) in scc_results {
                    let origin = rec.origin;
                    let steps = rec.steps;
                    proved_theorems.insert(
                        lemma.name.clone(),
                        ProvedTheorem {
                            params: lemma.params.iter().map(|(n, _)| n.clone()).collect(),
                            requires: lemma.requires.clone(),
                            ensures: lemma.ensures.clone(),
                            used_assumptions: scc_assumptions.clone(),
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
                    for ax in &scc_assumptions {
                        ledger.mark_obligation_assumption(&rec.obligation, ax.clone());
                    }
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
            }
            continue;
        }

        // Unjustified cyclic SCC: reject EVERY member!
        if scc.len() > 1 {
            let mut cycle = scc.clone();
            cycle.push(scc[0].clone());
            let v = KernelViolation::K6CircularLemmaDependency { cycle };
            let mod_ob = format!("proof_kernel::{}", spec.module_name);
            ledger.record_obligation(
                mod_ob.clone(),
                "proof-kernel",
                ObligationStatus::Failed,
                v.to_string(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: mod_ob.clone(),
                owner: Some(spec.module_name.clone()),
                clause: Some(mod_ob),
                path_id: None,
                phase: "proof-kernel".to_owned(),
                kind: v.failure_kind(),
                reason: v.to_string(),
                counterexample: None,
            });
            for n in &scc {
                match &theorem_map[n] {
                    TheoremItem::Lemma(lemma) => {
                        let contract_fp = fp_lemma_contract(lemma);
                        lemma_summaries.insert(
                            lemma.name.clone(),
                            LemmaDepSummary {
                                contract_fp,
                                proved: false,
                                satisfies_strict: false,
                            },
                        );
                        let ob = format!("lemma::{}", lemma.name);
                        ledger.record_obligation(
                            ob,
                            "proof-kernel",
                            ObligationStatus::Failed,
                            v.to_string(),
                            None,
                        );
                    }
                    TheoremItem::Law(law) => {
                        let contract_fp = fp_law_contract(law);
                        lemma_summaries.insert(
                            law.name.clone(),
                            LemmaDepSummary {
                                contract_fp,
                                proved: false,
                                satisfies_strict: false,
                            },
                        );
                        let ob = format!("lemma::law::{}", law.name);
                        ledger.record_obligation(
                            ob,
                            "trait-law",
                            ObligationStatus::Failed,
                            v.to_string(),
                            None,
                        );
                    }
                }
            }
            violations.push(v);
        } else {
            // Direct self-loop without `decreases` -> emit K2 violation on the lemma/law!
            let n = &scc[0];
            match &theorem_map[n] {
                TheoremItem::Lemma(lemma) => {
                    let contract_fp = fp_lemma_contract(lemma);
                    let v = KernelViolation::K2NonTerminatingLemma {
                        name: lemma.name.clone(),
                        reason: format!(
                            "direct self-recursion in `{}` without a verified `decreases` measure or structural `induct`",
                            lemma.name
                        ),
                    };
                    lemma_summaries.insert(
                        lemma.name.clone(),
                        LemmaDepSummary {
                            contract_fp,
                            proved: false,
                            satisfies_strict: false,
                        },
                    );
                    let ob = format!("lemma::{}", lemma.name);
                    ledger.record_obligation(
                        ob.clone(),
                        "proof-kernel",
                        ObligationStatus::Failed,
                        v.to_string(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(lemma.name.clone()),
                        clause: Some(ob),
                        path_id: Some("summary".to_owned()),
                        phase: "proof-kernel".to_owned(),
                        kind: v.failure_kind(),
                        reason: v.to_string(),
                        counterexample: None,
                    });
                    violations.push(v);
                }
                TheoremItem::Law(law) => {
                    let contract_fp = fp_law_contract(law);
                    let v = KernelViolation::K2NonTerminatingLemma {
                        name: law.name.clone(),
                        reason: format!("circular self-reference in `#law {}`", law.name),
                    };
                    lemma_summaries.insert(
                        law.name.clone(),
                        LemmaDepSummary {
                            contract_fp,
                            proved: false,
                            satisfies_strict: false,
                        },
                    );
                    let ob = format!("lemma::law::{}", law.name);
                    ledger.record_obligation(
                        ob.clone(),
                        "trait-law",
                        ObligationStatus::Failed,
                        v.to_string(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(format!("law::{}", law.name)),
                        clause: Some(ob),
                        path_id: Some("summary".to_owned()),
                        phase: "trait-law".to_owned(),
                        kind: v.failure_kind(),
                        reason: v.to_string(),
                        counterexample: None,
                    });
                    violations.push(v);
                }
            }
        }
    }

    // K1: Audit lemma references (`apply` / `rw`) inside function `#spec` `#proof` blocks and
    // standalone `#proof <target>` decls so deleting or revoking a consumed `#lemma` fails closed
    // and transitive `#axiom` assumptions are propagated!
    let mut check_attached_proof_lemmas = |ledger: &mut TrustLedger,
                                           target_name: &str,
                                           steps: &[ProofStep]|
     -> (bool, BTreeSet<String>) {
        let mut ok = true;
        let mut used_assumptions = BTreeSet::new();
        let mut referenced_lemmas = BTreeSet::new();
        let mut _expr_refs = BTreeSet::new();
        collect_proof_step_refs(steps, &mut referenced_lemmas, &mut _expr_refs);
        for dep in referenced_lemmas {
            if let Some(thm) = proved_theorems.get(&dep) {
                used_assumptions.extend(thm.used_assumptions.iter().cloned());
            } else {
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
        (ok, used_assumptions)
    };
    for sp in &spec.specs {
        let target_name = sp.target.join(".");
        for cl in &sp.clauses {
            if let FormalClause::ProofBlock(steps) = cl {
                let (_, used) = check_attached_proof_lemmas(ledger, &target_name, steps);
                for ax in used {
                    for ob in ledger
                        .obligations
                        .iter_mut()
                        .filter(|o| o.block_id == Some(sp.block_id))
                    {
                        ob.used_assumptions.insert(ax.clone());
                    }
                }
            }
        }
    }
    for (idx, pf) in spec.proofs.iter().enumerate() {
        let target_name = pf.target.join(".");
        let (mut pf_ok, mut pf_assumptions) =
            check_attached_proof_lemmas(ledger, &target_name, &pf.steps);
        for cl in &pf.clauses {
            if let FormalClause::ProofBlock(steps) = cl {
                let (ok2, ua2) = check_attached_proof_lemmas(ledger, &target_name, steps);
                pf_ok &= ok2;
                pf_assumptions.extend(ua2);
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
            for ax in &pf_assumptions {
                ledger.mark_obligation_assumption(&pf_ob, ax.clone());
            }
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
    used_assumptions: BTreeSet<String>,
}

/// Specification of a lemma participating in a well-founded recursive SCC (`decreases`).
#[derive(Clone, Debug)]
struct SccLemmaSpec {
    params: Vec<String>,
    requires: Vec<FormalExpr>,
    ensures: Vec<FormalExpr>,
    decreases: FormalExpr,
}

/// Context for kernel-verified well-founded recursion over a cyclic `#lemma` SCC.
struct SccInductCtx<'a> {
    caller_name: String,
    caller_decreases: FormalExpr,
    members: &'a BTreeMap<String, SccLemmaSpec>,
}

struct KernelStepState<'a> {
    owner_slice: &'a OwnerDependencySlice,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&'a dyn ProofReuseCache>,
    stats: &'a mut ProofReuseStats,
    ir: Option<&'a IrModule>,
    generics: &'a [String],
    verified_recursive_models: &'a BTreeSet<String>,
    model_domains: &'a BTreeMap<String, (Vec<String>, LogicExpr)>,
    step_count: usize,
    used_smt_alethe: bool,
    used_smt_trusted: bool,
    smt_total: usize,
    smt_replayed: usize,
    used_assumptions: BTreeSet<String>,
}

#[allow(clippy::too_many_arguments)]
fn check_single_lemma(
    lemma: &LemmaDecl,
    models: &BTreeMap<String, &ModelFnDecl>,
    illegal_models: &BTreeSet<String>,
    verified_recursive_models: &BTreeSet<String>,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    proved: &BTreeMap<String, ProvedTheorem>,
    scc_ctx: Option<&SccInductCtx<'_>>,
    ir: Option<&IrModule>,
    owner_slice: &OwnerDependencySlice,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
) -> Result<(ProofRecord, ObligationStatus, BTreeSet<String>), KernelViolation> {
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

    // F4: Reject any lemma referencing an invalid/illegal `#model`!
    if !illegal_models.is_empty() {
        let mut bad_refs = BTreeSet::new();
        for r in &lemma.requires {
            collect_expr_call_deps(r, illegal_models, &mut bad_refs);
        }
        for e in &lemma.ensures {
            collect_expr_call_deps(e, illegal_models, &mut bad_refs);
        }
        if let Some(dec) = &lemma.decreases {
            collect_expr_call_deps(dec, illegal_models, &mut bad_refs);
        }
        collect_proof_step_expr_call_deps(&lemma.proof, illegal_models, &mut bad_refs);
        if !bad_refs.is_empty() {
            return Err(KernelViolation::K2IllegalRecursiveModel {
                models: bad_refs.into_iter().collect(),
                reason: format!(
                    "lemma `{}` depends on illegal or undefined `#model`",
                    lemma.name
                ),
            });
        }
    }

    // F5: Validate ALL lemma parameter types AND type-check every `requires`/`ensures` clause
    // upfront BEFORE any model unfolding, algebraic simplification, or tactic execution!
    let mut lemma_var_tys: BTreeMap<String, LogicTy> = BTreeMap::new();
    for (pname, pty) in &lemma.params {
        let lt = resolve_kernel_ty(pty, &lemma.generics, ir).map_err(|err| {
            KernelViolation::K2DomainViolation {
                lemma: lemma.name.clone(),
                reason: format!("invalid type `{pty}` on parameter `{pname}`: {err}"),
            }
        })?;
        lemma_var_tys.insert(pname.clone(), lt);
    }
    let map_lemma_ty_err = |clause_desc: String, err: String| -> KernelViolation {
        if err.starts_with("undeclared identifier ") || err.starts_with("undeclared function ") {
            KernelViolation::SmtBackendFailed {
                lemma: lemma.name.clone(),
                kind: FailureKind::SolverError,
                reason: format!("{clause_desc}: {err}"),
            }
        } else {
            KernelViolation::K2DomainViolation {
                lemma: lemma.name.clone(),
                reason: format!("type error in {clause_desc}: {err}"),
            }
        }
    };
    for (ri, req) in lemma.requires.iter().enumerate() {
        let rt = infer_kernel_expr_ty(req, &lemma_var_tys, models, &lemma.generics, ir).map_err(
            |err| map_lemma_ty_err(format!("`requires` #{ri} of `{}`", lemma.name), err),
        )?;
        if rt != LogicTy::Bool {
            return Err(KernelViolation::K2DomainViolation {
                lemma: lemma.name.clone(),
                reason: format!(
                    "`requires` #{ri} of `{}` must be `bool`, found `{rt:?}`",
                    lemma.name
                ),
            });
        }
    }
    for (ei, ens) in lemma.ensures.iter().enumerate() {
        let et = infer_kernel_expr_ty(ens, &lemma_var_tys, models, &lemma.generics, ir)
            .map_err(|err| map_lemma_ty_err(format!("`ensures` #{ei} of `{}`", lemma.name), err))?;
        if et != LogicTy::Bool {
            return Err(KernelViolation::K2DomainViolation {
                lemma: lemma.name.clone(),
                reason: format!(
                    "`ensures` #{ei} of `{}` must be `bool`, found `{et:?}`",
                    lemma.name
                ),
            });
        }
    }

    // K2: Check if proof steps self-apply `lemma.name` directly (forbidden outside verified
    // `decreases` SCC induction or structural `induct`!).
    if scc_ctx.is_none() {
        for step in &lemma.proof {
            if step_calls_self(step, &lemma.name) {
                return Err(KernelViolation::K2NonTerminatingLemma {
                    name: lemma.name.clone(),
                    reason: format!(
                        "direct self-application of `{}` is forbidden; use `induct <var>` with strict sub-term `ih` or a verified `decreases` measure",
                        lemma.name
                    ),
                });
            }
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
        ir,
        generics: &lemma.generics,
        verified_recursive_models,
        model_domains,
        step_count: 0,
        used_smt_alethe: false,
        used_smt_trusted: false,
        smt_total: 0,
        smt_replayed: 0,
        used_assumptions: BTreeSet::new(),
    };

    // F5: Verify left-to-right Domain of Definition `D(requires[k])` under `requires[0..k]`!
    if lemma
        .requires
        .iter()
        .any(|r| formal_has_partial_ops_or_model_domain(r, kstate.model_domains))
    {
        verify_requires_domains(
            &lemma.name,
            &lemma.params,
            &lemma.requires,
            models,
            &mut kstate,
        )?;
    }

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
            scc_ctx,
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
        kstate.used_assumptions,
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
    scc_ctx: Option<&SccInductCtx<'_>>,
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
                let norm = normalize_expr_with_wf(
                    &cur_goal,
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    None,
                );
                if check_refl_sound(
                    lemma_name,
                    &cur_goal,
                    &norm,
                    params,
                    &local_hyps,
                    models,
                    ind_ctx,
                    kstate,
                )? {
                    return Ok(());
                }
                if local_hyps.is_empty()
                    && eval_closed_const_formal(&norm) == FormalExpr::Bool(false)
                {
                    return Err(KernelViolation::K8PropertyRefuted {
                        lemma: lemma_name.to_owned(),
                        reason: format!("`refl` refuted ground false proposition ({norm:?})"),
                    });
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
                    scc_ctx,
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
                    scc_ctx,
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
                    let reduced = normalize_expr_with_wf(
                        &cur_goal,
                        models,
                        kstate.verified_recursive_models,
                        &assumptions,
                        ind_ctx,
                    );
                    let mut branch_hyps = local_hyps.clone();
                    if assume_val {
                        branch_hyps.push(expr.clone());
                    } else {
                        branch_hyps.push(FormalExpr::Unary {
                            op: FormalUnOp::Not,
                            expr: Box::new(expr.clone()),
                        });
                    }
                    let case_path = format!("{path_tag}/cases_{idx}_{label}");
                    check_proof_steps(
                        lemma_name,
                        params,
                        &branch_hyps,
                        &reduced,
                        branch_steps,
                        models,
                        &local_proved,
                        ind_ctx,
                        scc_ctx,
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
                let norm = normalize_expr_with_wf(
                    &cur_goal,
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    Some(ctx),
                );
                if check_refl_sound(
                    lemma_name,
                    &cur_goal,
                    &norm,
                    params,
                    &local_hyps,
                    models,
                    Some(ctx),
                    kstate,
                )? {
                    return Ok(());
                }
                let unfolded_ih = InductCtx {
                    ind_var: ctx.ind_var.clone(),
                    tail_var: ctx.tail_var.clone(),
                    ih_goal: unfold_non_recursive_models(&ctx.ih_goal, models),
                };
                let unfolded = normalize_expr_with_wf(
                    &unfold_non_recursive_models(&norm, models),
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    Some(&unfolded_ih),
                );
                if check_refl_sound(
                    lemma_name,
                    &cur_goal,
                    &unfolded,
                    params,
                    &local_hyps,
                    models,
                    Some(&unfolded_ih),
                    kstate,
                )? {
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
                // Check well-founded cyclic SCC inductive call first when `scc_ctx` is active!
                if let Some(sctx) = scc_ctx
                    && let Some(target_spec) = sctx.members.get(lemma)
                {
                    if args.len() != target_spec.params.len() {
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: format!(
                                "`apply {lemma}` arity mismatch: expected {} argument(s), got {}",
                                target_spec.params.len(),
                                args.len()
                            ),
                        });
                    }
                    // Verify well-founded measure strict decrease:
                    // `0 <= M_target[args] && M_target[args] < M_caller` under `local_hyps`!
                    let inst_dec = subst_many(&target_spec.decreases, &target_spec.params, args);
                    let decrease_prop = FormalExpr::Binary {
                        op: FormalBinOp::And,
                        lhs: Box::new(FormalExpr::Binary {
                            op: FormalBinOp::Le,
                            lhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                            rhs: Box::new(inst_dec.clone()),
                        }),
                        rhs: Box::new(FormalExpr::Binary {
                            op: FormalBinOp::Lt,
                            lhs: Box::new(inst_dec),
                            rhs: Box::new(sctx.caller_decreases.clone()),
                        }),
                    };
                    let dec_ok = discharge_lemma_smt_goal(
                        lemma_name,
                        params,
                        &local_hyps,
                        &decrease_prop,
                        models,
                        format!("ensures_{goal_idx}::step_{idx}::decreases_{lemma}"),
                        "lemma_decreases",
                        path_tag,
                        kstate,
                    )
                    .is_ok();
                    if !dec_ok {
                        return Err(KernelViolation::K2NonTerminatingLemma {
                            name: sctx.caller_name.clone(),
                            reason: format!(
                                "inductive `apply {lemma}` failed well-founded strict decrease check on `decreases` measure"
                            ),
                        });
                    }
                    for (ri, req) in target_spec.requires.iter().enumerate() {
                        let inst_req = subst_many(req, &target_spec.params, args);
                        let req_norm = normalize_expr_with_wf(
                            &inst_req,
                            models,
                            kstate.verified_recursive_models,
                            &BTreeMap::new(),
                            ind_ctx,
                        );
                        let req_ok = check_refl_sound(
                            lemma_name,
                            &inst_req,
                            &req_norm,
                            params,
                            &local_hyps,
                            models,
                            ind_ctx,
                            kstate,
                        )
                        .unwrap_or(false)
                            || local_hyps
                                .iter()
                                .any(|h| exprs_equiv(h, &inst_req, models, ind_ctx))
                            || discharge_lemma_smt_goal(
                                lemma_name,
                                params,
                                &local_hyps,
                                &inst_req,
                                models,
                                format!("ensures_{goal_idx}::step_{idx}::scc_req_{ri}"),
                                "lemma_scc_req",
                                path_tag,
                                kstate,
                            )
                            .is_ok();
                        if !req_ok {
                            return Err(KernelViolation::K8ProofStepFailed {
                                lemma: lemma_name.to_owned(),
                                reason: format!(
                                    "inductive `apply {lemma}` failed: instantiated precondition `{inst_req:?}` is not satisfied"
                                ),
                            });
                        }
                    }
                    let mut ih_hyps = local_hyps.clone();
                    let mut matched = false;
                    for ens in &target_spec.ensures {
                        let inst_ens = subst_many(ens, &target_spec.params, args);
                        if exprs_equiv(&inst_ens, &cur_goal, models, ind_ctx) {
                            matched = true;
                            break;
                        }
                        ih_hyps.push(inst_ens);
                    }
                    if !matched {
                        // Also allow closing `cur_goal` via SMT using the instantiated IH postcondition!
                        if discharge_lemma_smt_goal(
                            lemma_name,
                            params,
                            &ih_hyps,
                            &cur_goal,
                            models,
                            format!("ensures_{goal_idx}::step_{idx}::scc_ih_close"),
                            "lemma_scc_ih",
                            path_tag,
                            kstate,
                        )
                        .is_ok()
                        {
                            matched = true;
                        }
                    }
                    if !matched {
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: format!(
                                "inductive `apply {lemma}` failed: instantiated IH does not entail goal `{cur_goal:?}`"
                            ),
                        });
                    }
                    return Ok(());
                }

                let Some(thm) = local_proved.get(lemma).cloned() else {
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
                    let req_norm = normalize_expr_with_wf(
                        &inst_req,
                        models,
                        kstate.verified_recursive_models,
                        &BTreeMap::new(),
                        ind_ctx,
                    );
                    let req_ok = check_refl_sound(
                        lemma_name,
                        &inst_req,
                        &req_norm,
                        params,
                        &local_hyps,
                        models,
                        ind_ctx,
                        kstate,
                    )
                    .unwrap_or(false)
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
                    if local_hyps.is_empty()
                        && eval_closed_const_formal(&cur_goal) == FormalExpr::Bool(false)
                    {
                        return Err(KernelViolation::K8PropertyRefuted {
                            lemma: lemma_name.to_owned(),
                            reason: format!(
                                "`apply {lemma}` failed on ground false goal `{cur_goal:?}`"
                            ),
                        });
                    }
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`apply {lemma}` failed: instantiated theorem statement does not entail goal `{cur_goal:?}`"
                        ),
                    });
                }
                // Propagate assumption taint transitively!
                kstate
                    .used_assumptions
                    .extend(thm.used_assumptions.iter().cloned());
                return Ok(());
            }
            ProofStep::Rw { lemma, reverse } => {
                let Some(thm) = local_proved.get(lemma).cloned() else {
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
                // Propagate assumption taint transitively!
                kstate
                    .used_assumptions
                    .extend(thm.used_assumptions.iter().cloned());
                cur_goal = rewritten;
                if is_last {
                    let norm = normalize_expr_with_wf(
                        &cur_goal,
                        models,
                        kstate.verified_recursive_models,
                        &BTreeMap::new(),
                        ind_ctx,
                    );
                    if check_refl_sound(
                        lemma_name,
                        &cur_goal,
                        &norm,
                        params,
                        &local_hyps,
                        models,
                        ind_ctx,
                        kstate,
                    )? {
                        return Ok(());
                    }
                }
            }
            ProofStep::Smt => {
                if try_prove_constructive_exists(
                    lemma_name,
                    params,
                    &local_hyps,
                    &cur_goal,
                    models,
                    format!("ensures_{goal_idx}::step_{idx}"),
                    path_tag,
                    kstate,
                )? {
                    return Ok(());
                }
                discharge_lemma_smt_goal(
                    lemma_name,
                    params,
                    &local_hyps,
                    &cur_goal,
                    models,
                    format!("ensures_{goal_idx}::step_{idx}"),
                    "lemma_smt",
                    path_tag,
                    kstate,
                )?;
                return Ok(());
            }
            ProofStep::Calc(chain) => {
                if chain.len() < 2 {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: "`calc` requires at least 2 expressions".to_owned(),
                    });
                }
                let norm_goal = normalize_expr_with_wf(
                    &cur_goal,
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    ind_ctx,
                );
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
                let first_norm = normalize_expr_with_wf(
                    &chain[0],
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    ind_ctx,
                );
                let last_norm = normalize_expr_with_wf(
                    chain.last().expect("len >= 2"),
                    models,
                    kstate.verified_recursive_models,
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
                    let norm_eq = normalize_expr_with_wf(
                        &eq,
                        models,
                        kstate.verified_recursive_models,
                        &BTreeMap::new(),
                        ind_ctx,
                    );
                    if check_refl_sound(
                        lemma_name,
                        &eq,
                        &norm_eq,
                        params,
                        &local_hyps,
                        models,
                        ind_ctx,
                        kstate,
                    )? {
                        continue;
                    }
                    discharge_lemma_smt_goal(
                        lemma_name,
                        params,
                        &local_hyps,
                        &eq,
                        models,
                        format!("ensures_{goal_idx}::step_{idx}::calc_{pair_idx}"),
                        "lemma_calc",
                        path_tag,
                        kstate,
                    )?;
                }
                return Ok(());
            }
            ProofStep::Have { name, prop, by } => {
                let before_assumptions = kstate.used_assumptions.clone();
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
                    scc_ctx,
                    goal_idx,
                    &have_path,
                    kstate,
                )?;
                let have_assumptions: BTreeSet<String> = kstate
                    .used_assumptions
                    .difference(&before_assumptions)
                    .cloned()
                    .collect();
                local_hyps.push(prop.clone());
                if !name.is_empty() {
                    local_proved.insert(
                        name.clone(),
                        ProvedTheorem {
                            params: Vec::new(),
                            requires: Vec::new(),
                            ensures: vec![prop.clone()],
                            used_assumptions: have_assumptions,
                        },
                    );
                }
            }
            ProofStep::Assert(e) => {
                let norm_e = normalize_expr_with_wf(
                    e,
                    models,
                    kstate.verified_recursive_models,
                    &BTreeMap::new(),
                    ind_ctx,
                );
                if !check_refl_sound(
                    lemma_name,
                    e,
                    &norm_e,
                    params,
                    &local_hyps,
                    models,
                    ind_ctx,
                    kstate,
                )? {
                    discharge_lemma_smt_goal(
                        lemma_name,
                        params,
                        &local_hyps,
                        e,
                        models,
                        format!("ensures_{goal_idx}::step_{idx}::assert"),
                        "lemma_assert",
                        path_tag,
                        kstate,
                    )?;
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

fn resolve_kernel_ty(
    ty: &str,
    generics: &[String],
    ir: Option<&IrModule>,
) -> Result<LogicTy, String> {
    resolve_model_ty(ty, generics, None, ir)
}

fn resolve_model_ty(
    ty: &str,
    generics: &[String],
    self_ty: Option<&str>,
    ir: Option<&IrModule>,
) -> Result<LogicTy, String> {
    let trimmed = ty.trim();
    if trimmed.is_empty() {
        return Err("missing type annotation".to_owned());
    }
    if trimmed.starts_with("Proof<") && trimmed.ends_with('>') {
        return Ok(LogicTy::Unit);
    }
    resolve_formal_ty_with_generics(trimmed, generics, self_ty, ir)
}

/// Checks a `FormalExpr` call argument (together with its inferred type) against `expected_ty`
/// using the exact same strict recursive compatibility rules as `expr.rs`, including recursive
/// `ListLit` length & element matching.
#[allow(clippy::too_many_arguments)]
fn check_formal_arg_ty_compat(
    arg_expr: &FormalExpr,
    arg_ty: &LogicTy,
    expected_ty: &LogicTy,
    is_model_call: bool,
    var_tys: &BTreeMap<String, LogicTy>,
    models: &BTreeMap<String, &ModelFnDecl>,
    generics: &[String],
    ir: Option<&IrModule>,
) -> Result<(), String> {
    if let FormalExpr::ListLit(elems) = arg_expr {
        match expected_ty {
            LogicTy::Array { elem, len } => {
                if elems.len() as u64 != *len {
                    return Err(format!(
                        "expected `{expected_ty:?}` (length {len}), found array literal of length {}",
                        elems.len()
                    ));
                }
                for (ei, e) in elems.iter().enumerate() {
                    let et = infer_kernel_expr_ty(e, var_tys, models, generics, ir)?;
                    check_formal_arg_ty_compat(
                        e,
                        &et,
                        elem,
                        is_model_call,
                        var_tys,
                        models,
                        generics,
                        ir,
                    )
                    .map_err(|msg| format!("array literal element #{ei}: {msg}"))?;
                }
                return Ok(());
            }
            LogicTy::Seq(elem) => {
                for (ei, e) in elems.iter().enumerate() {
                    let et = infer_kernel_expr_ty(e, var_tys, models, generics, ir)?;
                    check_formal_arg_ty_compat(
                        e,
                        &et,
                        elem,
                        is_model_call,
                        var_tys,
                        models,
                        generics,
                        ir,
                    )
                    .map_err(|msg| format!("list literal element #{ei}: {msg}"))?;
                }
                return Ok(());
            }
            _ => {
                return Err(format!("expected `{expected_ty:?}`, found `{arg_ty:?}`"));
            }
        }
    }
    if !is_call_arg_ty_compat(arg_ty, expected_ty, false, is_model_call) {
        return Err(format!("expected `{expected_ty:?}`, found `{arg_ty:?}`"));
    }
    Ok(())
}

fn model_short_name(name: &str) -> &str {
    let after_dot = name.rsplit('.').next().unwrap_or(name);
    after_dot.rsplit("::").next().unwrap_or(after_dot)
}

fn lookup_by_name_or_short<'a, T>(map: &'a BTreeMap<String, T>, callee: &str) -> Option<&'a T> {
    if let Some(exact) = map.get(callee) {
        return Some(exact);
    }
    let short = model_short_name(callee);
    let mut found: Option<&'a T> = None;
    for (k, v) in map {
        if model_short_name(k) == short {
            if found.is_some() {
                return None;
            }
            found = Some(v);
        }
    }
    found
}

fn formal_has_partial_ops_only(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Binary {
            op: FormalBinOp::Div | FormalBinOp::Mod | FormalBinOp::Shl | FormalBinOp::Shr,
            ..
        }
        | FormalExpr::Index { .. }
        | FormalExpr::Slice { .. }
        | FormalExpr::Cast { .. } => true,
        FormalExpr::Call { args, .. } | FormalExpr::ListLit(args) => {
            args.iter().any(formal_has_partial_ops_only)
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            formal_has_partial_ops_only(lhs) || formal_has_partial_ops_only(rhs)
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => formal_has_partial_ops_only(expr),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_has_partial_ops_only(cond)
                || formal_has_partial_ops_only(then_br)
                || formal_has_partial_ops_only(else_br)
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_has_partial_ops_only(receiver) || args.iter().any(formal_has_partial_ops_only)
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

fn formal_has_partial_ops_or_model_domain(
    e: &FormalExpr,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
) -> bool {
    match e {
        FormalExpr::Binary {
            op: FormalBinOp::Div | FormalBinOp::Mod | FormalBinOp::Shl | FormalBinOp::Shr,
            ..
        }
        | FormalExpr::Index { .. }
        | FormalExpr::Slice { .. }
        | FormalExpr::Cast { .. } => true,
        FormalExpr::Call { callee, args } => {
            lookup_by_name_or_short(model_domains, callee).is_some()
                || args
                    .iter()
                    .any(|a| formal_has_partial_ops_or_model_domain(a, model_domains))
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            formal_has_partial_ops_or_model_domain(lhs, model_domains)
                || formal_has_partial_ops_or_model_domain(rhs, model_domains)
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => {
            formal_has_partial_ops_or_model_domain(expr, model_domains)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_has_partial_ops_or_model_domain(cond, model_domains)
                || formal_has_partial_ops_or_model_domain(then_br, model_domains)
                || formal_has_partial_ops_or_model_domain(else_br, model_domains)
        }
        FormalExpr::ListLit(xs) => xs
            .iter()
            .any(|x| formal_has_partial_ops_or_model_domain(x, model_domains)),
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_has_partial_ops_or_model_domain(receiver, model_domains)
                || args
                    .iter()
                    .any(|a| formal_has_partial_ops_or_model_domain(a, model_domains))
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

type IntInterval = (FormalInt, FormalInt);

fn model_ret_intervals_from_map(
    models: &BTreeMap<String, &ModelFnDecl>,
    pw: u32,
) -> BTreeMap<String, IntInterval> {
    let mut out = BTreeMap::new();
    for (name, md) in models {
        if let Some(rty) = md.return_ty.as_deref()
            && let Some(w) = int_width_from_type_name(rty)
            && let Some(bounds) = w.bounds(pw)
        {
            out.insert(name.clone(), bounds);
        }
    }
    out
}

fn param_intervals_from_list(
    params: &[(String, String)],
    pw: u32,
) -> BTreeMap<String, IntInterval> {
    let mut out = BTreeMap::new();
    for (pname, pty) in params {
        if let Some(w) = int_width_from_type_name(pty)
            && let Some(bounds) = w.bounds(pw)
        {
            out.insert(pname.clone(), bounds);
        }
    }
    out
}

fn intersect_var_interval(
    env: &mut BTreeMap<String, IntInterval>,
    var: &str,
    new_lo: Option<FormalInt>,
    new_hi: Option<FormalInt>,
) -> bool {
    let cur = env.get(var).cloned();
    let (lo, hi) = match cur {
        Some((clo, chi)) => (
            match new_lo {
                Some(nl) => clo.max(nl),
                None => clo,
            },
            match new_hi {
                Some(nh) => chi.min(nh),
                None => chi,
            },
        ),
        None => match (new_lo, new_hi) {
            (Some(nl), Some(nh)) => (nl, nh),
            _ => return true,
        },
    };
    if lo > hi {
        return false;
    }
    env.insert(var.to_owned(), (lo, hi));
    true
}

fn negate_cmp_op(op: FormalBinOp) -> Option<FormalBinOp> {
    match op {
        FormalBinOp::Lt => Some(FormalBinOp::Ge),
        FormalBinOp::Le => Some(FormalBinOp::Gt),
        FormalBinOp::Gt => Some(FormalBinOp::Le),
        FormalBinOp::Ge => Some(FormalBinOp::Lt),
        FormalBinOp::Eq => Some(FormalBinOp::Ne),
        FormalBinOp::Ne => Some(FormalBinOp::Eq),
        _ => None,
    }
}

fn flip_cmp_op(op: FormalBinOp) -> Option<FormalBinOp> {
    match op {
        FormalBinOp::Lt => Some(FormalBinOp::Gt),
        FormalBinOp::Le => Some(FormalBinOp::Ge),
        FormalBinOp::Gt => Some(FormalBinOp::Lt),
        FormalBinOp::Ge => Some(FormalBinOp::Le),
        FormalBinOp::Eq => Some(FormalBinOp::Eq),
        FormalBinOp::Ne => Some(FormalBinOp::Ne),
        _ => None,
    }
}

/// Tightens variable integer intervals assuming `cond == truth`.
/// Returns `None` iff the branch condition is provably unreachable under `var_intervals`.
fn tighten_intervals_by_cond(
    cond: &FormalExpr,
    truth: bool,
    var_intervals: &BTreeMap<String, IntInterval>,
    model_ret_intervals: &BTreeMap<String, IntInterval>,
    pw: u32,
) -> Option<BTreeMap<String, IntInterval>> {
    match cond {
        FormalExpr::Bool(b) => {
            if *b == truth {
                Some(var_intervals.clone())
            } else {
                None
            }
        }
        FormalExpr::Unary {
            op: FormalUnOp::Not,
            expr,
        } => tighten_intervals_by_cond(expr, !truth, var_intervals, model_ret_intervals, pw),
        FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs,
            rhs,
        } => {
            if truth {
                let mid =
                    tighten_intervals_by_cond(lhs, true, var_intervals, model_ret_intervals, pw)?;
                tighten_intervals_by_cond(rhs, true, &mid, model_ret_intervals, pw)
            } else {
                Some(var_intervals.clone())
            }
        }
        FormalExpr::Binary {
            op: FormalBinOp::Or,
            lhs,
            rhs,
        } => {
            if !truth {
                let mid =
                    tighten_intervals_by_cond(lhs, false, var_intervals, model_ret_intervals, pw)?;
                tighten_intervals_by_cond(rhs, false, &mid, model_ret_intervals, pw)
            } else {
                Some(var_intervals.clone())
            }
        }
        FormalExpr::Binary { op, lhs, rhs }
            if matches!(
                op,
                FormalBinOp::Lt
                    | FormalBinOp::Le
                    | FormalBinOp::Gt
                    | FormalBinOp::Ge
                    | FormalBinOp::Eq
                    | FormalBinOp::Ne
            ) =>
        {
            let eff_op = if truth { *op } else { negate_cmp_op(*op)? };
            let mut next = var_intervals.clone();
            let l_int = infer_expr_int_interval(lhs, var_intervals, model_ret_intervals, pw);
            let r_int = infer_expr_int_interval(rhs, var_intervals, model_ret_intervals, pw);

            // Check immediate static infeasibility if both sides have intervals.
            if let (Some((llo, lhi)), Some((rlo, rhi))) = (&l_int, &r_int) {
                let impossible = match eff_op {
                    FormalBinOp::Lt => llo >= rhi,
                    FormalBinOp::Le => llo > rhi,
                    FormalBinOp::Gt => lhi <= rlo,
                    FormalBinOp::Ge => lhi < rlo,
                    FormalBinOp::Eq => lhi < rlo || rhi < llo,
                    FormalBinOp::Ne => llo == lhi && rlo == rhi && llo == rlo,
                    _ => false,
                };
                if impossible {
                    return None;
                }
            }

            let apply_bound = |env: &mut BTreeMap<String, IntInterval>,
                               var: &str,
                               cmp: FormalBinOp,
                               (blo, bhi): &IntInterval|
             -> bool {
                let one = FormalInt::one();
                match cmp {
                    FormalBinOp::Lt => intersect_var_interval(env, var, None, Some(bhi.sub(&one))),
                    FormalBinOp::Le => intersect_var_interval(env, var, None, Some(bhi.clone())),
                    FormalBinOp::Gt => intersect_var_interval(env, var, Some(blo.add(&one)), None),
                    FormalBinOp::Ge => intersect_var_interval(env, var, Some(blo.clone()), None),
                    FormalBinOp::Eq => {
                        intersect_var_interval(env, var, Some(blo.clone()), Some(bhi.clone()))
                    }
                    FormalBinOp::Ne if blo == bhi => {
                        if let Some((clo, chi)) = env.get(var).cloned() {
                            if &clo == blo && &chi == bhi {
                                return false;
                            }
                            if &clo == blo {
                                return intersect_var_interval(env, var, Some(blo.add(&one)), None);
                            }
                            if &chi == bhi {
                                return intersect_var_interval(env, var, None, Some(bhi.sub(&one)));
                            }
                        }
                        true
                    }
                    _ => true,
                }
            };

            if let FormalExpr::Ident(v) = lhs.as_ref()
                && let Some(ri) = &r_int
                && !apply_bound(&mut next, v, eff_op, ri)
            {
                return None;
            }
            if let FormalExpr::Ident(v) = rhs.as_ref()
                && let Some(li) = &l_int
                && let Some(flipped) = flip_cmp_op(eff_op)
                && !apply_bound(&mut next, v, flipped, li)
            {
                return None;
            }
            Some(next)
        }
        _ => Some(var_intervals.clone()),
    }
}

/// Sound exact [`FormalInt`] interval analyzer for integer expressions under known parameter
/// intervals, valid callee return-type intervals, and `if`-branch condition tightening.
fn infer_expr_int_interval(
    expr: &FormalExpr,
    var_intervals: &BTreeMap<String, IntInterval>,
    model_ret_intervals: &BTreeMap<String, IntInterval>,
    pw: u32,
) -> Option<IntInterval> {
    match expr {
        FormalExpr::Int(k) => Some((k.clone(), k.clone())),
        FormalExpr::Ident(name) => var_intervals.get(name).cloned(),
        FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr: inner,
        } => {
            let (lo, hi) = infer_expr_int_interval(inner, var_intervals, model_ret_intervals, pw)?;
            Some((hi.negate(), lo.negate()))
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let (llo, lhi) = infer_expr_int_interval(lhs, var_intervals, model_ret_intervals, pw)?;
            let (rlo, rhi) = infer_expr_int_interval(rhs, var_intervals, model_ret_intervals, pw)?;
            match op {
                FormalBinOp::Add => Some((llo.add(&rlo), lhi.add(&rhi))),
                FormalBinOp::Sub => Some((llo.sub(&rhi), lhi.sub(&rlo))),
                FormalBinOp::Mul => {
                    let prods = [llo.mul(&rlo), llo.mul(&rhi), lhi.mul(&rlo), lhi.mul(&rhi)];
                    let lo = prods.iter().min()?.clone();
                    let hi = prods.iter().max()?.clone();
                    Some((lo, hi))
                }
                FormalBinOp::Div => {
                    // Only valid when divisor interval strictly excludes zero.
                    if !(rlo.is_positive() || rhi.is_negative()) {
                        return None;
                    }
                    let (al, ah, bl, bh) = (
                        llo.to_signed_wide()?,
                        lhi.to_signed_wide()?,
                        rlo.to_signed_wide()?,
                        rhi.to_signed_wide()?,
                    );
                    let q1 = al.checked_div(bl)?;
                    let q2 = al.checked_div(bh)?;
                    let q3 = ah.checked_div(bl)?;
                    let q4 = ah.checked_div(bh)?;
                    let lo = q1.min(q2).min(q3).min(q4);
                    let hi = q1.max(q2).max(q3).max(q4);
                    Some((
                        FormalInt::from_signed_wide(lo),
                        FormalInt::from_signed_wide(hi),
                    ))
                }
                FormalBinOp::Mod => {
                    // Truncating `%` (sign of dividend, magnitude <= |divisor| - 1) when divisor != 0.
                    if !(rlo.is_positive() || rhi.is_negative()) {
                        return None;
                    }
                    let max_b = rlo.abs().max(rhi.abs());
                    let rem_bound = max_b.sub(&FormalInt::one());
                    let zero = FormalInt::zero();
                    if llo >= zero {
                        Some((zero, lhi.min(rem_bound)))
                    } else if lhi <= zero {
                        Some((llo.max(rem_bound.negate()), zero))
                    } else {
                        Some((llo.max(rem_bound.negate()), lhi.min(rem_bound)))
                    }
                }
                _ => None,
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let then_env =
                tighten_intervals_by_cond(cond, true, var_intervals, model_ret_intervals, pw);
            let else_env =
                tighten_intervals_by_cond(cond, false, var_intervals, model_ret_intervals, pw);
            match (then_env, else_env) {
                (Some(te), Some(ee)) => {
                    let (tlo, thi) =
                        infer_expr_int_interval(then_br, &te, model_ret_intervals, pw)?;
                    let (elo, ehi) =
                        infer_expr_int_interval(else_br, &ee, model_ret_intervals, pw)?;
                    Some((tlo.min(elo), thi.max(ehi)))
                }
                (Some(te), None) => infer_expr_int_interval(then_br, &te, model_ret_intervals, pw),
                (None, Some(ee)) => infer_expr_int_interval(else_br, &ee, model_ret_intervals, pw),
                (None, None) => None,
            }
        }
        FormalExpr::Cast { ty, .. } => int_width_from_type_name(ty).and_then(|w| w.bounds(pw)),
        FormalExpr::Call { callee, .. } => {
            lookup_by_name_or_short(model_ret_intervals, callee).cloned()
        }
        _ => None,
    }
}

fn formal_mk_and(a: FormalExpr, b: FormalExpr) -> FormalExpr {
    if a == FormalExpr::Bool(true) {
        return b;
    }
    if b == FormalExpr::Bool(true) {
        return a;
    }
    FormalExpr::Binary {
        op: FormalBinOp::And,
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

fn formal_mk_implies(a: FormalExpr, b: FormalExpr) -> FormalExpr {
    if b == FormalExpr::Bool(true) {
        return FormalExpr::Bool(true);
    }
    if a == FormalExpr::Bool(true) {
        return b;
    }
    FormalExpr::Binary {
        op: FormalBinOp::Implies,
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

fn extract_formal_arg_range_guard(
    arg: &FormalExpr,
    param_ty: &LogicTy,
    var_intervals: &BTreeMap<String, IntInterval>,
    model_ret_intervals: &BTreeMap<String, IntInterval>,
    pw: u32,
) -> FormalExpr {
    match (arg, param_ty) {
        (FormalExpr::ListLit(elems), LogicTy::Array { elem, .. } | LogicTy::Seq(elem)) => {
            elems.iter().fold(FormalExpr::Bool(true), |acc, e| {
                formal_mk_and(
                    acc,
                    extract_formal_arg_range_guard(e, elem, var_intervals, model_ret_intervals, pw),
                )
            })
        }
        (_, LogicTy::Int(w)) if w.is_machine() => {
            if let Some((lo, hi)) = w.bounds(pw) {
                let statically_in_range =
                    infer_expr_int_interval(arg, var_intervals, model_ret_intervals, pw)
                        .is_some_and(|(alo, ahi)| alo >= lo && ahi <= hi);
                if !statically_in_range {
                    let ge_lo = FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(FormalExpr::Int(lo)),
                        rhs: Box::new(arg.clone()),
                    };
                    let le_hi = FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(arg.clone()),
                        rhs: Box::new(FormalExpr::Int(hi)),
                    };
                    return formal_mk_and(ge_lo, le_hi);
                }
            }
            FormalExpr::Bool(true)
        }
        _ => FormalExpr::Bool(true),
    }
}

/// Extracts pre-unfolding `#model` call-site parameter-range domain obligations as a [`FormalExpr`],
/// respecting short-circuit connectives (`&&`, `||`, `==>`, `if-then-else`) and universal domain
/// closure over quantifiers (`forall`/`exists`), while skipping constraints already proved by
/// sound exact [`FormalInt`] interval analysis.
fn extract_model_call_domain_formal(
    expr: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    var_intervals: &BTreeMap<String, IntInterval>,
    model_ret_intervals: &BTreeMap<String, IntInterval>,
    pw: u32,
) -> FormalExpr {
    match expr {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => FormalExpr::Bool(true),
        FormalExpr::ListLit(xs) => xs.iter().fold(FormalExpr::Bool(true), |acc, x| {
            formal_mk_and(
                acc,
                extract_model_call_domain_formal(x, models, var_intervals, model_ret_intervals, pw),
            )
        }),
        FormalExpr::Unary { expr: inner, .. }
        | FormalExpr::Cast { expr: inner, .. }
        | FormalExpr::Field { base: inner, .. }
        | FormalExpr::Deref(inner)
        | FormalExpr::Old(inner)
        | FormalExpr::Final(inner)
        | FormalExpr::Contribution(inner)
        | FormalExpr::Lambda { body: inner, .. } => {
            extract_model_call_domain_formal(inner, models, var_intervals, model_ret_intervals, pw)
        }
        FormalExpr::Binary { op, lhs, rhs } => match op {
            FormalBinOp::And | FormalBinOp::Implies => {
                let da = extract_model_call_domain_formal(
                    lhs,
                    models,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                );
                let db = match tighten_intervals_by_cond(
                    lhs,
                    true,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                ) {
                    Some(t_env) => extract_model_call_domain_formal(
                        rhs,
                        models,
                        &t_env,
                        model_ret_intervals,
                        pw,
                    ),
                    None => FormalExpr::Bool(true),
                };
                formal_mk_and(da, formal_mk_implies((**lhs).clone(), db))
            }
            FormalBinOp::Or => {
                let da = extract_model_call_domain_formal(
                    lhs,
                    models,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                );
                let db = match tighten_intervals_by_cond(
                    lhs,
                    false,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                ) {
                    Some(f_env) => extract_model_call_domain_formal(
                        rhs,
                        models,
                        &f_env,
                        model_ret_intervals,
                        pw,
                    ),
                    None => FormalExpr::Bool(true),
                };
                let not_a = FormalExpr::Unary {
                    op: FormalUnOp::Not,
                    expr: lhs.clone(),
                };
                formal_mk_and(da, formal_mk_implies(not_a, db))
            }
            _ => formal_mk_and(
                extract_model_call_domain_formal(
                    lhs,
                    models,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                ),
                extract_model_call_domain_formal(
                    rhs,
                    models,
                    var_intervals,
                    model_ret_intervals,
                    pw,
                ),
            ),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let dc = extract_model_call_domain_formal(
                cond,
                models,
                var_intervals,
                model_ret_intervals,
                pw,
            );
            let dt =
                match tighten_intervals_by_cond(cond, true, var_intervals, model_ret_intervals, pw)
                {
                    Some(te) => extract_model_call_domain_formal(
                        then_br,
                        models,
                        &te,
                        model_ret_intervals,
                        pw,
                    ),
                    None => FormalExpr::Bool(true),
                };
            let df = match tighten_intervals_by_cond(
                cond,
                false,
                var_intervals,
                model_ret_intervals,
                pw,
            ) {
                Some(ee) => {
                    extract_model_call_domain_formal(else_br, models, &ee, model_ret_intervals, pw)
                }
                None => FormalExpr::Bool(true),
            };
            let not_c = FormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: cond.clone(),
            };
            formal_mk_and(
                dc,
                formal_mk_and(
                    formal_mk_implies((**cond).clone(), dt),
                    formal_mk_implies(not_c, df),
                ),
            )
        }
        FormalExpr::Call { callee, args } => {
            let mut acc = args.iter().fold(FormalExpr::Bool(true), |a, arg| {
                formal_mk_and(
                    a,
                    extract_model_call_domain_formal(
                        arg,
                        models,
                        var_intervals,
                        model_ret_intervals,
                        pw,
                    ),
                )
            });
            if let Some(md) = lookup_by_name_or_short(models, callee) {
                if md.params.len() != args.len() {
                    return FormalExpr::Bool(false);
                }
                for ((_pname, pty), arg) in md.params.iter().zip(args.iter()) {
                    if let Ok(param_ty) =
                        resolve_formal_ty_with_generics(pty, &md.generics, None, None)
                    {
                        acc = formal_mk_and(
                            acc,
                            extract_formal_arg_range_guard(
                                arg,
                                &param_ty,
                                var_intervals,
                                model_ret_intervals,
                                pw,
                            ),
                        );
                    } else if let Some(w) = int_width_from_type_name(pty) {
                        acc = formal_mk_and(
                            acc,
                            extract_formal_arg_range_guard(
                                arg,
                                &LogicTy::Int(w),
                                var_intervals,
                                model_ret_intervals,
                                pw,
                            ),
                        );
                    }
                }
            }
            acc
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            let mut acc = extract_model_call_domain_formal(
                receiver,
                models,
                var_intervals,
                model_ret_intervals,
                pw,
            );
            for arg in args {
                acc = formal_mk_and(
                    acc,
                    extract_model_call_domain_formal(
                        arg,
                        models,
                        var_intervals,
                        model_ret_intervals,
                        pw,
                    ),
                );
            }
            acc
        }
        FormalExpr::Index { base, index } => formal_mk_and(
            extract_model_call_domain_formal(base, models, var_intervals, model_ret_intervals, pw),
            extract_model_call_domain_formal(index, models, var_intervals, model_ret_intervals, pw),
        ),
        FormalExpr::Slice { base, start, end } => {
            let mut acc = extract_model_call_domain_formal(
                base,
                models,
                var_intervals,
                model_ret_intervals,
                pw,
            );
            if let Some(s) = start {
                acc = formal_mk_and(
                    acc,
                    extract_model_call_domain_formal(
                        s,
                        models,
                        var_intervals,
                        model_ret_intervals,
                        pw,
                    ),
                );
            }
            if let Some(en) = end {
                acc = formal_mk_and(
                    acc,
                    extract_model_call_domain_formal(
                        en,
                        models,
                        var_intervals,
                        model_ret_intervals,
                        pw,
                    ),
                );
            }
            acc
        }
        FormalExpr::Quant { var, ty, body, .. } => {
            let mut inner_intervals = var_intervals.clone();
            if let Some(w) = int_width_from_type_name(ty)
                && let Some(bounds) = w.bounds(pw)
            {
                inner_intervals.insert(var.clone(), bounds);
            } else {
                inner_intervals.remove(var);
            }
            let d_body = extract_model_call_domain_formal(
                body,
                models,
                &inner_intervals,
                model_ret_intervals,
                pw,
            );
            if d_body == FormalExpr::Bool(true) {
                FormalExpr::Bool(true)
            } else {
                FormalExpr::Quant {
                    kind: FormalQuant::Forall,
                    var: var.clone(),
                    ty: ty.clone(),
                    body: Box::new(d_body),
                }
            }
        }
    }
}

fn expr_has_any_call(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Call { .. } | FormalExpr::MethodCall { .. } => true,
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => expr_has_any_call(lhs) || expr_has_any_call(rhs),
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => expr_has_any_call(expr),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => expr_has_any_call(cond) || expr_has_any_call(then_br) || expr_has_any_call(else_br),
        FormalExpr::ListLit(xs) => xs.iter().any(expr_has_any_call),
        FormalExpr::Slice { base, start, end } => {
            expr_has_any_call(base)
                || start.as_deref().is_some_and(expr_has_any_call)
                || end.as_deref().is_some_and(expr_has_any_call)
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

fn expr_node_count(e: &FormalExpr) -> usize {
    match e {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => 1,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => 1 + expr_node_count(expr),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => 1 + expr_node_count(lhs) + expr_node_count(rhs),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => 1 + expr_node_count(cond) + expr_node_count(then_br) + expr_node_count(else_br),
        FormalExpr::Slice { base, start, end } => {
            1 + expr_node_count(base)
                + start.as_deref().map_or(0, expr_node_count)
                + end.as_deref().map_or(0, expr_node_count)
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            1 + xs.iter().map(expr_node_count).sum::<usize>()
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            1 + expr_node_count(receiver) + args.iter().map(expr_node_count).sum::<usize>()
        }
    }
}

fn unfold_verified_models_once(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive: &BTreeSet<String>,
) -> FormalExpr {
    match e {
        FormalExpr::Call { callee, args } => {
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| unfold_verified_models_once(a, models, verified_recursive))
                .collect();
            if let Some(md) = models.get(callee)
                && let Some(body) = &md.body
                && md.params.len() == nargs.len()
                && !expr_has_lambda(body)
                && (verified_recursive.contains(callee) || !expr_mentions_call(body, callee))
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
            lhs: Box::new(unfold_verified_models_once(lhs, models, verified_recursive)),
            rhs: Box::new(unfold_verified_models_once(rhs, models, verified_recursive)),
        },
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(unfold_verified_models_once(
                expr,
                models,
                verified_recursive,
            )),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = unfold_verified_models_once(cond, models, verified_recursive);
            match fold_const_formal(&c) {
                FormalExpr::Bool(true) => {
                    unfold_verified_models_once(then_br, models, verified_recursive)
                }
                FormalExpr::Bool(false) => {
                    unfold_verified_models_once(else_br, models, verified_recursive)
                }
                _ => FormalExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(unfold_verified_models_once(
                        then_br,
                        models,
                        verified_recursive,
                    )),
                    else_br: Box::new(unfold_verified_models_once(
                        else_br,
                        models,
                        verified_recursive,
                    )),
                },
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(unfold_verified_models_once(
                receiver,
                models,
                verified_recursive,
            )),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| unfold_verified_models_once(a, models, verified_recursive))
                .collect(),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| unfold_verified_models_once(x, models, verified_recursive))
                .collect(),
        ),
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(unfold_verified_models_once(
                base,
                models,
                verified_recursive,
            )),
            index: Box::new(unfold_verified_models_once(
                index,
                models,
                verified_recursive,
            )),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(unfold_verified_models_once(
                base,
                models,
                verified_recursive,
            )),
            start: start
                .as_ref()
                .map(|s| Box::new(unfold_verified_models_once(s, models, verified_recursive))),
            end: end
                .as_ref()
                .map(|en| Box::new(unfold_verified_models_once(en, models, verified_recursive))),
        },
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => FormalExpr::Quant {
            kind: *kind,
            var: var.clone(),
            ty: ty.clone(),
            body: Box::new(unfold_verified_models_once(
                body,
                models,
                verified_recursive,
            )),
        },
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(unfold_verified_models_once(
                expr,
                models,
                verified_recursive,
            )),
            ty: ty.clone(),
        },
        other => other.clone(),
    }
}

fn unfold_smt_models(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive: &BTreeSet<String>,
) -> FormalExpr {
    let smt_models: BTreeMap<String, &ModelFnDecl> = models
        .iter()
        .filter(|(_, m)| m.body.as_ref().is_some_and(|b| !expr_has_lambda(b)))
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    if smt_models.is_empty() {
        return e.clone();
    }
    let mut cur = e.clone();
    // Unfold non-recursive models first.
    for _ in 0..8 {
        let next = unfold_non_recursive_models(&cur, &smt_models);
        if next == cur || expr_node_count(&next) > 2048 {
            break;
        }
        cur = next;
    }
    // Bounded unfolding for verified well-founded recursive models ONLY (NEVER illegal models!).
    if !verified_recursive.is_empty() {
        for _ in 0..4 {
            let next = unfold_verified_models_once(&cur, &smt_models, verified_recursive);
            let folded = fold_const_formal(&next);
            if folded == cur || expr_node_count(&folded) > 1024 {
                break;
            }
            cur = folded;
        }
    }
    cur
}

/// Sound Ackermannization of residual calls to **verified recursive `#model`s**:
/// replaces each residual call `m(a1, ..., ak)` with a fresh typed placeholder variable
/// `__rcall_i : ret_ty` and emits pairwise congruence axioms
/// `(a1 == b1 && ... && ak == bk) ==> (__rcall_i == __rcall_j)`.
/// Stays inside pure `QF_LIA` / `QF_SLIA` and NEVER introduces false axioms!
struct ResidualModelAckermann<'a> {
    models: &'a BTreeMap<String, &'a ModelFnDecl>,
    verified_recursive: &'a BTreeSet<String>,
    ir: Option<&'a IrModule>,
    /// `(callee, args) -> (placeholder_ident, ret_ty)`
    instances: Vec<(String, Vec<FormalExpr>, String, LogicTy)>,
}

impl<'a> ResidualModelAckermann<'a> {
    fn rewrite(&mut self, e: &FormalExpr) -> FormalExpr {
        match e {
            FormalExpr::Call { callee, args } => {
                let rargs: Vec<FormalExpr> = args.iter().map(|a| self.rewrite(a)).collect();
                if self.verified_recursive.contains(callee)
                    && let Some(md) = self.models.get(callee)
                    && md.params.len() == rargs.len()
                {
                    if let Some((_, _, ident, _)) = self
                        .instances
                        .iter()
                        .find(|(c, a, _, _)| c == callee && a == &rargs)
                    {
                        return FormalExpr::Ident(ident.clone());
                    }
                    let ret_ty = md
                        .return_ty
                        .as_deref()
                        .and_then(|t| resolve_formal_ty(t, self.ir).ok())
                        .unwrap_or(LogicTy::Int(IntWidth::MathInt));
                    let ident = format!("__rcall_{}", self.instances.len());
                    self.instances
                        .push((callee.clone(), rargs, ident.clone(), ret_ty));
                    return FormalExpr::Ident(ident);
                }
                FormalExpr::Call {
                    callee: callee.clone(),
                    args: rargs,
                }
            }
            FormalExpr::Unary { op, expr } => FormalExpr::Unary {
                op: *op,
                expr: Box::new(self.rewrite(expr)),
            },
            FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
                op: *op,
                lhs: Box::new(self.rewrite(lhs)),
                rhs: Box::new(self.rewrite(rhs)),
            },
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => FormalExpr::If {
                cond: Box::new(self.rewrite(cond)),
                then_br: Box::new(self.rewrite(then_br)),
                else_br: Box::new(self.rewrite(else_br)),
            },
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => FormalExpr::MethodCall {
                receiver: Box::new(self.rewrite(receiver)),
                method: method.clone(),
                args: args.iter().map(|a| self.rewrite(a)).collect(),
            },
            FormalExpr::ListLit(xs) => {
                FormalExpr::ListLit(xs.iter().map(|x| self.rewrite(x)).collect())
            }
            FormalExpr::Index { base, index } => FormalExpr::Index {
                base: Box::new(self.rewrite(base)),
                index: Box::new(self.rewrite(index)),
            },
            FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
                base: Box::new(self.rewrite(base)),
                start: start.as_ref().map(|s| Box::new(self.rewrite(s))),
                end: end.as_ref().map(|en| Box::new(self.rewrite(en))),
            },
            FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
                expr: Box::new(self.rewrite(expr)),
                ty: ty.clone(),
            },
            other => other.clone(),
        }
    }

    fn congruence_axioms(&self) -> Vec<FormalExpr> {
        let mut out = Vec::new();
        for i in 0..self.instances.len() {
            for j in (i + 1)..self.instances.len() {
                if self.instances[i].0 != self.instances[j].0 {
                    continue;
                }
                let args_i = &self.instances[i].1;
                let args_j = &self.instances[j].1;
                if args_i.len() != args_j.len() {
                    continue;
                }
                let eq_res = FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs: Box::new(FormalExpr::Ident(self.instances[i].2.clone())),
                    rhs: Box::new(FormalExpr::Ident(self.instances[j].2.clone())),
                };
                if args_i.is_empty() {
                    out.push(eq_res);
                } else {
                    let mut conj: Option<FormalExpr> = None;
                    for (ai, aj) in args_i.iter().zip(args_j.iter()) {
                        let eq_a = FormalExpr::Binary {
                            op: FormalBinOp::Eq,
                            lhs: Box::new(ai.clone()),
                            rhs: Box::new(aj.clone()),
                        };
                        conj = Some(match conj {
                            None => eq_a,
                            Some(prev) => FormalExpr::Binary {
                                op: FormalBinOp::And,
                                lhs: Box::new(prev),
                                rhs: Box::new(eq_a),
                            },
                        });
                    }
                    out.push(FormalExpr::Binary {
                        op: FormalBinOp::Implies,
                        lhs: Box::new(conj.expect("non-empty")),
                        rhs: Box::new(eq_res),
                    });
                }
            }
        }
        out
    }
}

struct BuiltLemmaVc {
    vc: SmtVc,
    /// Optional pre-simplification domain obligation `D(goal)` (when non-trivial).
    domain_vc: Option<SmtVc>,
}

#[allow(clippy::too_many_arguments)]
fn build_lemma_smt_vc_typed(
    name: &str,
    params: &[(String, String)],
    generics: &[String],
    requires: &[FormalExpr],
    goal: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive: &BTreeSet<String>,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    ir: Option<&IrModule>,
    pointer_width: u32,
    allow_vacuous: bool,
) -> Result<BuiltLemmaVc, String> {
    let pw = normalize_pointer_width(pointer_width);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut range_hyps: Vec<String> = Vec::new();
    let mut uses_seq = false;
    let mut uses_fp_or_bv = false;

    for (p, ty) in params {
        let logic_ty = resolve_kernel_ty(ty, generics, ir)?;
        let smt_ty = logic_ty.smt_sort();
        if matches!(logic_ty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
            uses_seq = true;
        }
        if matches!(logic_ty, LogicTy::Float(_)) {
            uses_fp_or_bv = true;
        }
        let sym = env.alloc_sym(smt_ty, p.clone());
        // Emit exact machine integer range bounds (`0 <= x <= 255` for `u8`, etc. via `FormalInt`)!
        if let Some(guard) = logic_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        bound_params.insert(p.clone(), (sym, logic_ty));
    }

    // Extract pre-unfolding `#model` call-site parameter-range obligations BEFORE unfolding!
    let param_intervals = param_intervals_from_list(params, pw);
    let model_ret_intervals = model_ret_intervals_from_map(models, pw);
    let raw_call_dom =
        extract_model_call_domain_formal(goal, models, &param_intervals, &model_ret_intervals, pw);

    // Unfold verified models and Ackermannize any residual verified recursive model calls.
    let mut ack = ResidualModelAckermann {
        models,
        verified_recursive,
        ir,
        instances: Vec::new(),
    };
    let unfolded_reqs: Vec<FormalExpr> = requires
        .iter()
        .map(|r| {
            let u = unfold_smt_models(r, models, verified_recursive);
            ack.rewrite(&u)
        })
        .collect();
    let unfolded_call_dom = if raw_call_dom == FormalExpr::Bool(true) {
        None
    } else {
        let u = unfold_smt_models(&raw_call_dom, models, verified_recursive);
        Some(ack.rewrite(&u))
    };
    let unfolded_goal_raw = unfold_smt_models(goal, models, verified_recursive);
    let unfolded_goal = ack.rewrite(&unfolded_goal_raw);
    let cong_axioms = ack.congruence_axioms();

    for (_, _, rcall_ident, rcall_ty) in &ack.instances {
        let sym = env.alloc_sym(rcall_ty.smt_sort(), rcall_ident.clone());
        if matches!(rcall_ty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
            uses_seq = true;
        }
        if matches!(rcall_ty, LogicTy::Float(_)) {
            uses_fp_or_bv = true;
        }
        if let Some(guard) = rcall_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        bound_params.insert(rcall_ident.clone(), (sym, rcall_ty.clone()));
    }

    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut qvar_counter = 0usize;

    let mut lower_in_lemma = |e: &FormalExpr| -> Result<LogicExpr, String> {
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: bound_params.clone(),
            qvar_counter,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let logic = ctx.lower_to_logic(e).map_err(|err| err.into_string())?;
        qvar_counter = ctx.qvar_counter;
        Ok(logic)
    };

    let goal_logic = lower_in_lemma(&unfolded_goal)?;
    let mut dom_env = DomainEnv::with_pointer_width(pw);
    for (mname, (mparams, mdom)) in model_domains {
        dom_env.register_callee_domain(mname.clone(), mparams.clone(), mdom.clone());
    }
    let mut goal_dom = domain_of_definition(&goal_logic, &dom_env);
    if let Some(cdom) = &unfolded_call_dom {
        let cdom_logic = lower_in_lemma(cdom)?;
        goal_dom = conjoin_domain(cdom_logic, goal_dom);
    }
    let concl = goal_logic.emit_smt_for_width(pw);

    let mut hyps = range_hyps;
    for r in &unfolded_reqs {
        let r_logic = lower_in_lemma(r)?;
        hyps.push(r_logic.emit_smt_for_width(pw));
    }
    for ax in &cong_axioms {
        let ax_logic = lower_in_lemma(ax)?;
        hyps.push(ax_logic.emit_smt_for_width(pw));
    }

    let select_logic = |concl_s: &str, hyps_s: &[String], declared: &BTreeMap<String, String>| {
        let all_strs = std::iter::once(concl_s).chain(hyps_s.iter().map(String::as_str));
        let mut q = false;
        let mut seq = uses_seq;
        let mut fp_bv = uses_fp_or_bv;
        for s in all_strs {
            if s.contains("(forall ") || s.contains("(exists ") {
                q = true;
            }
            if s.contains("seq.") {
                seq = true;
            }
            if s.contains("fp.") || s.contains("int2bv") || s.contains("bv2nat") {
                fp_bv = true;
            }
        }
        if declared.values().any(|s| s.contains("Seq")) {
            seq = true;
        }
        if declared.values().any(|s| s.contains("FloatingPoint")) {
            fp_bv = true;
        }
        if q || fp_bv {
            "ALL"
        } else if seq {
            "QF_SLIA"
        } else {
            "QF_LIA"
        }
    };

    let decls = env.declarations();
    let domain_vc = if is_trivially_true(&goal_dom) {
        None
    } else {
        let dom_smt = goal_dom.emit_smt_for_width(pw);
        let dom_logic = select_logic(&dom_smt, &hyps, &env.declared);
        Some(SmtVc {
            name: format!("{name}::domain"),
            logic: dom_logic.to_owned(),
            declarations: decls.clone(),
            hypotheses: hyps.clone(),
            conclusion: dom_smt,
            allow_vacuous,
        })
    };

    let logic = select_logic(&concl, &hyps, &env.declared);
    let vc = SmtVc {
        name: name.to_owned(),
        logic: logic.to_owned(),
        declarations: decls,
        hypotheses: hyps,
        conclusion: concl,
        allow_vacuous,
    };
    Ok(BuiltLemmaVc { vc, domain_vc })
}

fn extract_signed_int_literal(e: &FormalExpr) -> Option<FormalInt> {
    match e {
        FormalExpr::Int(v) => Some(v.clone()),
        FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr,
        } => extract_signed_int_literal(expr).map(|v| v.negate()),
        _ => None,
    }
}

fn collect_exists_int_candidates(var: &str, e: &FormalExpr, out: &mut Vec<FormalInt>) {
    match e {
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs,
            rhs,
        } => {
            if matches!(lhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && let Some(v) = extract_signed_int_literal(rhs)
                && !out.contains(&v)
            {
                out.push(v);
            } else if matches!(rhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && let Some(v) = extract_signed_int_literal(lhs)
                && !out.contains(&v)
            {
                out.push(v);
            }
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_exists_int_candidates(var, lhs, out);
            collect_exists_int_candidates(var, rhs, out);
        }
        FormalExpr::Unary { expr, .. } => collect_exists_int_candidates(var, expr, out),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_exists_int_candidates(var, cond, out);
            collect_exists_int_candidates(var, then_br, out);
            collect_exists_int_candidates(var, else_br, out);
        }
        _ => {}
    }
}

/// Evaluates a closed constant `FormalExpr` including safe truncating `/` and `%` when the
/// divisor is non-zero (NEVER divides/mods by zero).
fn eval_closed_const_formal(e: &FormalExpr) -> FormalExpr {
    match e {
        FormalExpr::Unary { op, expr } => {
            let inner = eval_closed_const_formal(expr);
            match (op, &inner) {
                (FormalUnOp::Not, FormalExpr::Bool(b)) => FormalExpr::Bool(!b),
                (FormalUnOp::Neg, FormalExpr::Int(v)) => FormalExpr::Int(v.negate()),
                _ => FormalExpr::Unary {
                    op: *op,
                    expr: Box::new(inner),
                },
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = eval_closed_const_formal(lhs);
            match (op, &l) {
                (FormalBinOp::And, FormalExpr::Bool(false)) => return FormalExpr::Bool(false),
                (FormalBinOp::Or, FormalExpr::Bool(true)) => return FormalExpr::Bool(true),
                (FormalBinOp::Implies, FormalExpr::Bool(false)) => return FormalExpr::Bool(true),
                _ => {}
            }
            let r = eval_closed_const_formal(rhs);
            match (op, &l, &r) {
                (FormalBinOp::Div, FormalExpr::Int(a), FormalExpr::Int(b)) if !b.is_zero() => {
                    if let (Some(ai), Some(bi)) = (a.to_signed_wide(), b.to_signed_wide())
                        && let Some(q) = ai.checked_div(bi)
                    {
                        return FormalExpr::Int(FormalInt::from_signed_wide(q));
                    }
                    FormalExpr::Binary {
                        op: *op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                    }
                }
                (FormalBinOp::Mod, FormalExpr::Int(a), FormalExpr::Int(b)) if !b.is_zero() => {
                    if let (Some(ai), Some(bi)) = (a.to_signed_wide(), b.to_signed_wide()) {
                        let rem = if ai == i128::MIN && bi == -1 {
                            0
                        } else {
                            ai % bi
                        };
                        return FormalExpr::Int(FormalInt::from_signed_wide(rem));
                    }
                    FormalExpr::Binary {
                        op: *op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                    }
                }
                _ => fold_const_formal(&FormalExpr::Binary {
                    op: *op,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                }),
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = eval_closed_const_formal(cond);
            match c {
                FormalExpr::Bool(true) => eval_closed_const_formal(then_br),
                FormalExpr::Bool(false) => eval_closed_const_formal(else_br),
                _ => FormalExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(eval_closed_const_formal(then_br)),
                    else_br: Box::new(eval_closed_const_formal(else_br)),
                },
            }
        }
        other => fold_const_formal(other),
    }
}

/// Sound constructive existential witness checker in the proof kernel (Item 03):
/// 1. Type-checks the existential goal and verifies pre-simplification `∀ x ∈ Domain(T). D(body)`
///    via quantifier-free universal introduction (a witness NEVER hides undefinedness on another input!).
/// 2. Extracts candidate concrete witnesses `w` and verifies `w ∈ Domain(T)` (exact machine bounds!).
/// 3. Verifies `body[var := w]` evaluates soundly to `Bool(true)` in the kernel (`ProvedKernel`)
///    without crashing `cvc5 1.1.2` Alethe proof generation!
#[allow(clippy::too_many_arguments)]
fn try_prove_constructive_exists(
    lemma_name: &str,
    params: &[(String, String)],
    local_hyps: &[FormalExpr],
    goal: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    program_point: String,
    path_tag: &str,
    kstate: &mut KernelStepState<'_>,
) -> Result<bool, KernelViolation> {
    let FormalExpr::Quant {
        kind: FormalQuant::Exists,
        var,
        ty,
        body,
    } = goal
    else {
        return Ok(false);
    };

    // 1. Validate all parameter types and the existential variable type + goal typing.
    let mut var_tys: BTreeMap<String, LogicTy> = BTreeMap::new();
    for (p, pty) in params {
        let Ok(lt) = resolve_kernel_ty(pty, kstate.generics, kstate.ir) else {
            return Ok(false);
        };
        var_tys.insert(p.clone(), lt);
    }
    let Ok(q_ty) = resolve_kernel_ty(ty, kstate.generics, kstate.ir) else {
        return Ok(false);
    };
    if infer_kernel_expr_ty(goal, &var_tys, models, kstate.generics, kstate.ir).is_err() {
        return Ok(false);
    }

    // 2. Verify pre-simplification `∀ var ∈ Domain(q_ty). D(body)` via quantifier-free universal
    //    introduction BEFORE considering any witness!
    let mut params_with_var: Vec<(String, String)> =
        params.iter().filter(|(p, _)| p != var).cloned().collect();
    params_with_var.push((var.clone(), ty.clone()));

    let built_body = build_lemma_smt_vc_typed(
        lemma_name,
        &params_with_var,
        kstate.generics,
        local_hyps,
        body,
        models,
        kstate.verified_recursive_models,
        kstate.model_domains,
        kstate.ir,
        kstate.pointer_width,
        false,
    )
    .map_err(|reason| KernelViolation::SmtBackendFailed {
        lemma: lemma_name.to_owned(),
        kind: FailureKind::SolverError,
        reason: format!("failed lowering existential body for domain check: {reason}"),
    })?;

    if let Some(dom_vc) = &built_body.domain_vc {
        let dom_gkey = ProofGoalKey {
            owner_def: kstate.owner_slice.owner_def.clone(),
            program_point: format!("{program_point}::exists_domain"),
            obligation_kind: "lemma_exists_domain".to_owned(),
            path_id: path_tag.to_owned(),
            exit_phase: "kernel".to_owned(),
        };
        let (dres, dorigin) = check_vc_with_cache(
            dom_vc,
            &dom_gkey,
            kstate.owner_slice.dependency_slice_fp,
            kstate.pointer_width,
            kstate.solver,
            kstate.strict,
            kstate.cache,
            Some(kstate.stats),
        );
        kstate.smt_total += 1;
        if dorigin == ProofOrigin::Replayed {
            kstate.smt_replayed += 1;
        }
        if !dres.is_proved(kstate.strict) {
            let fkind = dres.failure_kind();
            if !fkind.is_genuine_property_rejection() {
                return Err(KernelViolation::SmtBackendFailed {
                    lemma: lemma_name.to_owned(),
                    kind: fkind,
                    reason: dres.error.unwrap_or_else(|| {
                        format!(
                            "SMT backend did not discharge universal domain D(exists) (status={:?}, vacuity={:?})",
                            dres.conclusion, dres.vacuity
                        )
                    }),
                });
            }
            return Err(KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason: "pre-simplification domain of definition `∀ x: T, D(body)` failed for existential goal (witness cannot hide undefinedness on another input)".to_owned(),
            });
        }
        if dres.alethe_report.is_some() {
            kstate.used_smt_alethe = true;
        } else {
            kstate.used_smt_trusted = true;
        }
    }

    // 3. Collect candidate concrete witnesses strictly inside `Domain(q_ty)` and verify `body[var := w]`.
    let pw = normalize_pointer_width(kstate.pointer_width);
    let mut candidates: Vec<FormalExpr> = Vec::new();
    match q_ty {
        LogicTy::Bool => {
            candidates.push(FormalExpr::Bool(false));
            candidates.push(FormalExpr::Bool(true));
        }
        LogicTy::Int(width) => {
            let mut int_cands: Vec<FormalInt> = Vec::new();
            collect_exists_int_candidates(var, body, &mut int_cands);
            for small in [0i64, 1, -1, 2, -2] {
                let v = FormalInt::from_i64(small);
                if !int_cands.contains(&v) {
                    int_cands.push(v);
                }
            }
            if let Some((lo, hi)) = width.bounds(pw) {
                if !int_cands.contains(&lo) {
                    int_cands.push(lo.clone());
                }
                if !int_cands.contains(&hi) {
                    int_cands.push(hi.clone());
                }
                // Filter strictly to `w ∈ [lo, hi]`!
                int_cands.retain(|v| v.in_range(&lo, &hi));
            }
            for v in int_cands {
                candidates.push(FormalExpr::Int(v));
            }
        }
        _ => return Ok(false),
    }

    for cand in candidates {
        let inst = subst_var(body, var, &cand);
        let unfolded = unfold_smt_models(&inst, models, kstate.verified_recursive_models);
        if eval_closed_const_formal(&unfolded) == FormalExpr::Bool(true) {
            return Ok(true);
        }
    }

    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn discharge_lemma_smt_goal(
    lemma_name: &str,
    params: &[(String, String)],
    local_hyps: &[FormalExpr],
    goal: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    program_point: String,
    obligation_kind: &str,
    path_tag: &str,
    kstate: &mut KernelStepState<'_>,
) -> Result<(), KernelViolation> {
    let built = build_lemma_smt_vc_typed(
        lemma_name,
        params,
        kstate.generics,
        local_hyps,
        goal,
        models,
        kstate.verified_recursive_models,
        kstate.model_domains,
        kstate.ir,
        kstate.pointer_width,
        false,
    )
    .map_err(|reason| KernelViolation::SmtBackendFailed {
        lemma: lemma_name.to_owned(),
        kind: FailureKind::SolverError,
        reason: format!("failed lowering lemma formula: {reason}"),
    })?;

    // 1. Pre-simplification Domain of Definition `D(goal)` MUST hold BEFORE discharging `goal`!
    if let Some(dom_vc) = &built.domain_vc {
        let dom_gkey = ProofGoalKey {
            owner_def: kstate.owner_slice.owner_def.clone(),
            program_point: format!("{program_point}::domain"),
            obligation_kind: format!("{obligation_kind}_domain"),
            path_id: path_tag.to_owned(),
            exit_phase: "kernel".to_owned(),
        };
        let (dres, dorigin) = check_vc_with_cache(
            dom_vc,
            &dom_gkey,
            kstate.owner_slice.dependency_slice_fp,
            kstate.pointer_width,
            kstate.solver,
            kstate.strict,
            kstate.cache,
            Some(kstate.stats),
        );
        kstate.smt_total += 1;
        if dorigin == ProofOrigin::Replayed {
            kstate.smt_replayed += 1;
        }
        if !dres.is_proved(kstate.strict) {
            let fkind = dres.failure_kind();
            if !fkind.is_genuine_property_rejection() {
                return Err(KernelViolation::SmtBackendFailed {
                    lemma: lemma_name.to_owned(),
                    kind: fkind,
                    reason: dres.error.unwrap_or_else(|| {
                        format!(
                            "SMT backend did not discharge domain obligation D(e) (status={:?}, vacuity={:?})",
                            dres.conclusion, dres.vacuity
                        )
                    }),
                });
            }
            return Err(KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason: dres.error.unwrap_or_else(|| {
                    "pre-simplification domain of definition D(e) failed (undefined operation such as div/mod by zero, out-of-bounds index, or out-of-range `#model` argument)".to_owned()
                }),
            });
        }
        if dres.alethe_report.is_some() {
            kstate.used_smt_alethe = true;
        } else {
            kstate.used_smt_trusted = true;
        }
    }

    // 2. Discharge the goal itself.
    let gkey = ProofGoalKey {
        owner_def: kstate.owner_slice.owner_def.clone(),
        program_point,
        obligation_kind: obligation_kind.to_owned(),
        path_id: path_tag.to_owned(),
        exit_phase: "kernel".to_owned(),
    };
    let (res, origin) = check_vc_with_cache(
        &built.vc,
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
        return Err(KernelViolation::K8PropertyRefuted {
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
    Ok(())
}

/// Verifies left-to-right Domain of Definition `D(requires[k])` under `requires[0..k]`.
fn verify_requires_domains(
    lemma_name: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    models: &BTreeMap<String, &ModelFnDecl>,
    kstate: &mut KernelStepState<'_>,
) -> Result<(), KernelViolation> {
    let pw = normalize_pointer_width(kstate.pointer_width);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut range_hyps: Vec<String> = Vec::new();
    for (p, ty) in params {
        let logic_ty = resolve_kernel_ty(ty, kstate.generics, kstate.ir).map_err(|reason| {
            KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason,
            }
        })?;
        let sym = env.alloc_sym(logic_ty.smt_sort(), p.clone());
        if let Some(guard) = logic_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        bound_params.insert(p.clone(), (sym, logic_ty));
    }
    let param_intervals = param_intervals_from_list(params, pw);
    let model_ret_intervals = model_ret_intervals_from_map(models, pw);
    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut qvar_counter = 0usize;
    let mut lowered_reqs = Vec::with_capacity(requires.len());
    let mut req_call_doms: Vec<Option<LogicExpr>> = Vec::with_capacity(requires.len());
    for req in requires {
        let raw_call_dom = extract_model_call_domain_formal(
            req,
            models,
            &param_intervals,
            &model_ret_intervals,
            pw,
        );
        let unfolded = unfold_smt_models(req, models, kstate.verified_recursive_models);
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir: kstate.ir,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: bound_params.clone(),
            qvar_counter,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let logic =
            ctx.lower_to_logic(&unfolded)
                .map_err(|err| KernelViolation::K2DomainViolation {
                    lemma: lemma_name.to_owned(),
                    reason: format!("invalid `requires` clause: {}", err.into_string()),
                })?;
        qvar_counter = ctx.qvar_counter;
        lowered_reqs.push(logic);
        if raw_call_dom == FormalExpr::Bool(true) {
            req_call_doms.push(None);
        } else {
            let unfolded_cd =
                unfold_smt_models(&raw_call_dom, models, kstate.verified_recursive_models);
            let mut cd_ctx = crate::expr::FormalEvalCtx {
                cur: &empty_env,
                entry: &empty_env,
                func: None,
                ir: kstate.ir,
                extra: &empty_extra,
                contrib_deltas: None,
                declared: &mut env.declared,
                bound_vars: bound_params.clone(),
                qvar_counter,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: true,
            };
            let cd_logic = cd_ctx.lower_to_logic(&unfolded_cd).map_err(|err| {
                KernelViolation::K2DomainViolation {
                    lemma: lemma_name.to_owned(),
                    reason: format!("invalid `requires` call-site domain: {}", err.into_string()),
                }
            })?;
            qvar_counter = cd_ctx.qvar_counter;
            req_call_doms.push(Some(cd_logic));
        }
    }
    let mut dom_env = DomainEnv::with_pointer_width(pw);
    for (mname, (mparams, mdom)) in kstate.model_domains {
        dom_env.register_callee_domain(mname.clone(), mparams.clone(), mdom.clone());
    }
    let obligations = requires_domain_obligations(&lowered_reqs, &dom_env);
    for (idx, (prior, mut dom)) in obligations.into_iter().enumerate() {
        if let Some(cd) = req_call_doms.get(idx).and_then(|o| o.clone()) {
            dom = conjoin_domain(cd, dom);
        }
        if is_trivially_true(&dom) {
            continue;
        }
        let mut hyps = range_hyps.clone();
        for p in prior {
            hyps.push(p.emit_smt_for_width(pw));
        }
        let dom_smt = dom.emit_smt_for_width(pw);
        let logic = if dom_smt.contains("(forall ")
            || dom_smt.contains("(exists ")
            || dom_smt.contains("fp.")
            || hyps
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("fp."))
        {
            "ALL"
        } else if dom_smt.contains("seq.")
            || hyps.iter().any(|h| h.contains("seq."))
            || env.declared.values().any(|s| s.contains("Seq"))
        {
            "QF_SLIA"
        } else {
            "QF_LIA"
        };
        let vc = SmtVc {
            name: format!("{lemma_name}::requires_{idx}::domain"),
            logic: logic.to_owned(),
            declarations: env.declarations(),
            hypotheses: hyps,
            conclusion: dom_smt,
            allow_vacuous: false,
        };
        let res = check_vc(&vc, kstate.solver, kstate.strict);
        if !res.is_proved(kstate.strict) {
            return Err(KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason: format!(
                    "left-to-right domain of definition `D(requires[{idx}])` failed for `{lemma_name}`"
                ),
            });
        }
    }
    Ok(())
}

fn resolve_ir_fn_for_kernel<'a>(
    ir: &'a IrModule,
    callee: &str,
) -> Option<&'a zil_ir::body::Function> {
    let exact: Vec<&zil_ir::body::Function> =
        ir.functions.iter().filter(|f| f.name == callee).collect();
    if exact.len() == 1 {
        return Some(exact[0]);
    }
    if exact.len() > 1 {
        return None;
    }
    let by_suffix: Vec<&zil_ir::body::Function> = if !callee.contains('.') && !callee.contains("::")
    {
        ir.functions
            .iter()
            .filter(|f| callee_short_name(&f.name) == callee)
            .collect()
    } else {
        let dot_suffix = format!(".{callee}");
        let colon_suffix = format!("::{callee}");
        ir.functions
            .iter()
            .filter(|f| f.name.ends_with(&dot_suffix) || f.name.ends_with(&colon_suffix))
            .collect()
    };
    if by_suffix.len() == 1 {
        return Some(by_suffix[0]);
    }
    None
}

fn resolve_ir_method_for_kernel<'a>(
    ir: &'a IrModule,
    adt_name: &str,
    method: &str,
) -> Option<&'a zil_ir::body::Function> {
    let exact_dot = format!("{adt_name}.{method}");
    let exact_colon = format!("{adt_name}::{method}");
    let exact: Vec<&zil_ir::body::Function> = ir
        .functions
        .iter()
        .filter(|f| f.name == exact_dot || f.name == exact_colon)
        .collect();
    if exact.len() == 1 {
        return Some(exact[0]);
    }
    if exact.len() > 1 {
        return None;
    }
    let dot_suffix = format!(".{adt_name}.{method}");
    let colon_suffix = format!(".{adt_name}::{method}");
    let suffixed: Vec<&zil_ir::body::Function> = ir
        .functions
        .iter()
        .filter(|f| f.name.ends_with(&dot_suffix) || f.name.ends_with(&colon_suffix))
        .collect();
    if suffixed.len() == 1 {
        return Some(suffixed[0]);
    }
    if suffixed.len() > 1 {
        return None;
    }
    // Fallback to short ADT name ONLY when the method's `self` parameter matches the exact
    // qualified `adt_name` (never silently binding `m1.Item.m` to `m2.Item.m`).
    let adt_short = callee_short_name(adt_name);
    let by_short: Vec<&zil_ir::body::Function> = ir
        .functions
        .iter()
        .filter(|f| {
            let segs: Vec<&str> = f.name.split(['.', ':']).filter(|s| !s.is_empty()).collect();
            let name_ok = segs.len() >= 2
                && segs[segs.len() - 1] == method
                && (segs[segs.len() - 2] == adt_short || segs[segs.len() - 2] == adt_name);
            if !name_ok {
                return false;
            }
            let self_ty_id = f
                .sig
                .params
                .first()
                .copied()
                .or_else(|| f.body.locals.first().map(|l| l.ty));
            match self_ty_id.map(|tid| logic_ty_from_ir(ir, tid)) {
                Some(LogicTy::Adt { name: self_adt, .. }) => self_adt == adt_name,
                _ => false,
            }
        })
        .collect();
    if by_short.len() == 1 {
        Some(by_short[0])
    } else {
        None
    }
}

/// Checks strict name-binding and type well-formedness of a `FormalExpr` for `#model` body
/// validation, `#lemma`/`#law` upfront checking, `refl` soundness, and Lean 4 export:
/// - Rejects ALL undeclared identifiers and undeclared function calls (NO internal-call bypass!).
/// - Rejects field access on non-ADT types (e.g. `x.id` on `x: i64`) and nonexistent fields on
///   known IR structs.
/// - Rejects ill-typed operations (`true + 1`, `bool == i64`, `if` branch mismatch, non-bool
///   `filter` predicate, unknown methods, arity/argument mismatches, fixed-size array length or
///   element mismatches, slice-to-array coercions, nominal ADT and generic instantiation mismatches).
fn infer_kernel_expr_ty(
    e: &FormalExpr,
    var_tys: &BTreeMap<String, LogicTy>,
    models: &BTreeMap<String, &ModelFnDecl>,
    generics: &[String],
    ir: Option<&IrModule>,
) -> Result<LogicTy, String> {
    match e {
        FormalExpr::Bool(_) => Ok(LogicTy::Bool),
        FormalExpr::Int(_) => Ok(LogicTy::Int(IntWidth::MathInt)),
        FormalExpr::Str(_) => Ok(LogicTy::Str),
        FormalExpr::EmptySeq => Ok(LogicTy::Seq(Box::new(LogicTy::Unknown))),
        FormalExpr::Ident(id) => var_tys
            .get(id)
            .cloned()
            .ok_or_else(|| format!("undeclared identifier `{id}` in proof/model expression")),
        FormalExpr::ListLit(xs) => {
            let mut elem_ty: Option<LogicTy> = None;
            for (i, x) in xs.iter().enumerate() {
                let t = infer_kernel_expr_ty(x, var_tys, models, generics, ir)?;
                elem_ty = Some(match elem_ty {
                    None => t,
                    Some(prev) => unify_list_elem_tys(&prev, &t, false)
                        .map_err(|msg| format!("list literal element #{i}: {msg}"))?,
                });
            }
            Ok(LogicTy::Array {
                elem: Box::new(elem_ty.unwrap_or(LogicTy::Unknown)),
                len: xs.len() as u64,
            })
        }
        FormalExpr::Unary { op, expr } => {
            let t = infer_kernel_expr_ty(expr, var_tys, models, generics, ir)?;
            match op {
                FormalUnOp::Not => {
                    if t != LogicTy::Bool {
                        return Err(format!("boolean `!` expects `bool`, found `{t:?}`"));
                    }
                    Ok(LogicTy::Bool)
                }
                FormalUnOp::Neg => {
                    if !matches!(t, LogicTy::Int(_) | LogicTy::Float(_)) {
                        return Err(format!("unary `-` expects numeric type, found `{t:?}`"));
                    }
                    Ok(t)
                }
                FormalUnOp::WrappingNeg | FormalUnOp::BitNot => {
                    if !matches!(t, LogicTy::Int(_)) {
                        return Err(format!("integer unary op expects integer, found `{t:?}`"));
                    }
                    Ok(t)
                }
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let lt = infer_kernel_expr_ty(lhs, var_tys, models, generics, ir)?;
            let rt = infer_kernel_expr_ty(rhs, var_tys, models, generics, ir)?;
            match op {
                FormalBinOp::Add
                | FormalBinOp::Sub
                | FormalBinOp::Mul
                | FormalBinOp::Div
                | FormalBinOp::Mod => match (&lt, &rt) {
                    (LogicTy::Int(_), LogicTy::Int(_)) => Ok(LogicTy::Int(IntWidth::MathInt)),
                    (LogicTy::Float(a), LogicTy::Float(b)) if a == b => Ok(LogicTy::Float(*a)),
                    _ => Err(format!(
                        "arithmetic operator `{op:?}` requires matching numeric operands, found `{lt:?}` and `{rt:?}`"
                    )),
                },
                FormalBinOp::WrappingAdd
                | FormalBinOp::WrappingSub
                | FormalBinOp::WrappingMul
                | FormalBinOp::BitAnd
                | FormalBinOp::BitOr
                | FormalBinOp::BitXor
                | FormalBinOp::Shl
                | FormalBinOp::Shr => {
                    if !matches!(lt, LogicTy::Int(_)) || !matches!(rt, LogicTy::Int(_)) {
                        return Err(format!(
                            "integer operator `{op:?}` requires integer operands, found `{lt:?}` and `{rt:?}`"
                        ));
                    }
                    Ok(lt)
                }
                FormalBinOp::Concat => {
                    let l_elem = match &lt {
                        LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                        _ => {
                            return Err(format!(
                                "`++` requires sequence/array LHS, found `{lt:?}`"
                            ));
                        }
                    };
                    let r_elem = match &rt {
                        LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                        _ => {
                            return Err(format!(
                                "`++` requires sequence/array RHS, found `{rt:?}`"
                            ));
                        }
                    };
                    let elem = if matches!(l_elem, LogicTy::Unknown) {
                        r_elem
                    } else if matches!(r_elem, LogicTy::Unknown) {
                        l_elem
                    } else {
                        unify_list_elem_tys(&l_elem, &r_elem, false)
                            .map_err(|msg| format!("`++` element type mismatch: {msg}"))?
                    };
                    Ok(LogicTy::Seq(Box::new(elem)))
                }
                FormalBinOp::And | FormalBinOp::Or | FormalBinOp::Implies | FormalBinOp::Iff => {
                    if lt != LogicTy::Bool || rt != LogicTy::Bool {
                        return Err(format!(
                            "logical operator `{op:?}` requires `bool` operands, found `{lt:?}` and `{rt:?}`"
                        ));
                    }
                    Ok(LogicTy::Bool)
                }
                FormalBinOp::Lt | FormalBinOp::Le | FormalBinOp::Gt | FormalBinOp::Ge => {
                    let ok = matches!((&lt, &rt), (LogicTy::Int(_), LogicTy::Int(_)))
                        || matches!((&lt, &rt), (LogicTy::Float(a), LogicTy::Float(b)) if a == b);
                    if !ok {
                        return Err(format!(
                            "comparison `{op:?}` requires compatible numeric operands, found `{lt:?}` and `{rt:?}`"
                        ));
                    }
                    Ok(LogicTy::Bool)
                }
                FormalBinOp::Eq | FormalBinOp::Ne => {
                    if !lt.is_eq_compat(&rt, false) {
                        return Err(format!(
                            "equality `{op:?}` type mismatch: `{lt:?}` vs `{rt:?}`"
                        ));
                    }
                    Ok(LogicTy::Bool)
                }
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let ct = infer_kernel_expr_ty(cond, var_tys, models, generics, ir)?;
            if ct != LogicTy::Bool {
                return Err(format!("`if` condition must be `bool`, found `{ct:?}`"));
            }
            let tt = infer_kernel_expr_ty(then_br, var_tys, models, generics, ir)?;
            let et = infer_kernel_expr_ty(else_br, var_tys, models, generics, ir)?;
            unify_if_branch_tys(&tt, &et, false)
        }
        FormalExpr::Cast { expr, ty } => {
            let _ = infer_kernel_expr_ty(expr, var_tys, models, generics, ir)?;
            resolve_kernel_ty(ty, generics, ir)
        }
        FormalExpr::Field { base, name } => {
            let bt = infer_kernel_expr_ty(base, var_tys, models, generics, ir)?;
            let LogicTy::Adt {
                name: adt_name,
                type_args,
            } = bt
            else {
                return Err(format!(
                    "cannot access field `.{name}` on non-struct type `{bt:?}`"
                ));
            };
            if let Some(ir_mod) = ir {
                let exact: Vec<&zil_ir::body::AdtDef> = (0..ir_mod.tys.adt_count())
                    .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
                    .filter(|a| a.name == adt_name)
                    .collect();
                let adt_opt = if exact.len() == 1 {
                    Some(exact[0])
                } else if !adt_name.contains('.') && !adt_name.contains("::") {
                    let by_short: Vec<&zil_ir::body::AdtDef> = (0..ir_mod.tys.adt_count())
                        .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
                        .filter(|a| callee_short_name(&a.name) == adt_name)
                        .collect();
                    if by_short.len() == 1 {
                        Some(by_short[0])
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(adt) = adt_opt {
                    if let Some(variant) = adt.variants.first() {
                        if let Some(field) = variant.fields.iter().find(|f| f.name == *name) {
                            return Ok(logic_ty_from_ir_with_subst(ir_mod, field.ty, &type_args));
                        }
                        return Err(format!("struct `{adt_name}` has no field named `{name}`"));
                    }
                    return Err(format!(
                        "type `{adt_name}` has no fields (cannot access `.{name}`)"
                    ));
                }
            }
            if generics.iter().any(|g| g == &adt_name) || adt_name == "Self" {
                return Ok(LogicTy::Int(IntWidth::MathInt));
            }
            Err(format!(
                "cannot resolve field `.{name}` on undeclared struct `{adt_name}`"
            ))
        }
        FormalExpr::Deref(inner)
        | FormalExpr::Old(inner)
        | FormalExpr::Final(inner)
        | FormalExpr::Contribution(inner) => {
            infer_kernel_expr_ty(inner, var_tys, models, generics, ir)
        }
        FormalExpr::Index { base, index } => {
            let bt = infer_kernel_expr_ty(base, var_tys, models, generics, ir)?;
            let it = infer_kernel_expr_ty(index, var_tys, models, generics, ir)?;
            if !matches!(it, LogicTy::Int(_)) {
                return Err(format!("index must be integer, found `{it:?}`"));
            }
            match bt {
                LogicTy::Seq(elem) | LogicTy::Array { elem, .. } => Ok(*elem),
                _ => Err(format!("cannot index non-sequence type `{bt:?}`")),
            }
        }
        FormalExpr::Slice { base, start, end } => {
            let bt = infer_kernel_expr_ty(base, var_tys, models, generics, ir)?;
            if let Some(s) = start {
                let st = infer_kernel_expr_ty(s, var_tys, models, generics, ir)?;
                if !matches!(st, LogicTy::Int(_)) {
                    return Err(format!("slice start must be integer, found `{st:?}`"));
                }
            }
            if let Some(en) = end {
                let et = infer_kernel_expr_ty(en, var_tys, models, generics, ir)?;
                if !matches!(et, LogicTy::Int(_)) {
                    return Err(format!("slice end must be integer, found `{et:?}`"));
                }
            }
            match bt {
                LogicTy::Seq(elem) | LogicTy::Array { elem, .. } => Ok(LogicTy::Seq(elem)),
                _ => Err(format!("cannot slice non-sequence type `{bt:?}`")),
            }
        }
        FormalExpr::Call { callee, args } => {
            let mut arg_tys = Vec::with_capacity(args.len());
            for a in args {
                arg_tys.push(infer_kernel_expr_ty(a, var_tys, models, generics, ir)?);
            }
            // Built-in logic functions.
            match (callee.as_str(), arg_tys.as_slice()) {
                ("Seq.empty" | "seq_empty" | "empty", []) => {
                    return Ok(LogicTy::Seq(Box::new(LogicTy::Unknown)));
                }
                ("is_nan" | "is_finite" | "is_infinite", [LogicTy::Float(_)]) => {
                    return Ok(LogicTy::Bool);
                }
                ("len", [LogicTy::Seq(_) | LogicTy::Array { .. } | LogicTy::Str]) => {
                    return Ok(LogicTy::Int(IntWidth::MathInt));
                }
                _ => {}
            }
            // Declared `#model` functions (exact match first, then unambiguous short name).
            if let Some(md) = lookup_by_name_or_short(models, callee) {
                if md.params.len() != arg_tys.len() {
                    return Err(format!(
                        "call `{callee}` arity mismatch: expected {}, got {}",
                        md.params.len(),
                        arg_tys.len()
                    ));
                }
                for (ai, ((arg_expr, actual_ty), (pname, pty_str))) in
                    args.iter().zip(arg_tys.iter()).zip(&md.params).enumerate()
                {
                    let expected_ty = resolve_model_ty(pty_str, &md.generics, None, ir)?;
                    check_formal_arg_ty_compat(
                        arg_expr,
                        actual_ty,
                        &expected_ty,
                        true,
                        var_tys,
                        models,
                        generics,
                        ir,
                    )
                    .map_err(|detail| {
                        format!(
                            "call `{callee}` argument #{} (`{pname}`) type mismatch: {detail}",
                            ai + 1
                        )
                    })?;
                }
                if let Some(rty) = &md.return_ty {
                    return resolve_model_ty(rty, &md.generics, None, ir);
                }
                return Ok(LogicTy::Int(IntWidth::MathInt));
            }
            // Declared functions in Body IR (e.g. pure helpers referenced by `#model` or `#lemma`).
            if let Some(ir_mod) = ir
                && let Some(func) = resolve_ir_fn_for_kernel(ir_mod, callee)
            {
                let expected_argc = func.body.param_count as usize;
                if expected_argc != arg_tys.len() {
                    return Err(format!(
                        "call `{callee}` arity mismatch: expected {expected_argc}, got {}",
                        arg_tys.len()
                    ));
                }
                for (ai, (arg_expr, actual_ty)) in args.iter().zip(arg_tys.iter()).enumerate() {
                    if let Some(param_ty_id) = func
                        .sig
                        .params
                        .get(ai)
                        .copied()
                        .or_else(|| func.body.locals.get(ai).map(|l| l.ty))
                    {
                        let expected_ty = logic_ty_from_ir(ir_mod, param_ty_id);
                        check_formal_arg_ty_compat(
                            arg_expr,
                            actual_ty,
                            &expected_ty,
                            false,
                            var_tys,
                            models,
                            generics,
                            ir,
                        )
                        .map_err(|detail| {
                            format!(
                                "call `{callee}` argument #{} type mismatch: {detail}",
                                ai + 1
                            )
                        })?;
                    }
                }
                return Ok(logic_ty_from_ir(ir_mod, func.sig.result));
            }
            Err(format!(
                "undeclared function `{callee}` in proof/model expression"
            ))
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            if matches!(receiver.as_ref(), FormalExpr::Ident(id) if id == "Seq")
                && method == "empty"
                && args.is_empty()
            {
                return Ok(LogicTy::Seq(Box::new(LogicTy::Unknown)));
            }
            let rt = infer_kernel_expr_ty(receiver, var_tys, models, generics, ir)?;
            match method.as_str() {
                "seq" | "view" if args.is_empty() => match rt {
                    LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => Ok(LogicTy::Seq(e)),
                    _ => Err(format!(
                        "`.{method}()` requires sequence/array, found `{rt:?}`"
                    )),
                },
                "len" if args.is_empty() => {
                    if !matches!(rt, LogicTy::Seq(_) | LogicTy::Array { .. } | LogicTy::Str) {
                        return Err(format!(
                            "`.len()` requires sequence or string, found `{rt:?}`"
                        ));
                    }
                    Ok(LogicTy::Int(IntWidth::MathInt))
                }
                "is_empty" if args.is_empty() => {
                    if !matches!(rt, LogicTy::Seq(_) | LogicTy::Array { .. } | LogicTy::Str) {
                        return Err(format!(
                            "`.is_empty()` requires sequence or string, found `{rt:?}`"
                        ));
                    }
                    Ok(LogicTy::Bool)
                }
                "head" if args.is_empty() => match rt {
                    LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => Ok(*e),
                    _ => Err(format!("`.head()` requires sequence, found `{rt:?}`")),
                },
                "tail" if args.is_empty() => match rt {
                    LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => Ok(LogicTy::Seq(e)),
                    _ => Err(format!("`.tail()` requires sequence, found `{rt:?}`")),
                },
                "is_prefix_of" if args.len() == 1 => {
                    if !matches!(rt, LogicTy::Seq(_) | LogicTy::Array { .. }) {
                        return Err(format!(
                            "`.is_prefix_of()` requires sequence receiver, found `{rt:?}`"
                        ));
                    }
                    let at = infer_kernel_expr_ty(&args[0], var_tys, models, generics, ir)?;
                    if !matches!(at, LogicTy::Seq(_) | LogicTy::Array { .. })
                        || !rt.is_eq_compat(&at, false)
                    {
                        return Err(format!(
                            "`.is_prefix_of()` requires compatible sequence argument, found `{at:?}`"
                        ));
                    }
                    Ok(LogicTy::Bool)
                }
                "filter" if args.len() == 1 => {
                    let elem_ty = match &rt {
                        LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                        _ => return Err(format!("`filter` requires sequence, found `{rt:?}`")),
                    };
                    let FormalExpr::Lambda {
                        params: lparams,
                        body,
                    } = &args[0]
                    else {
                        return Err("`filter` requires a lambda predicate argument".to_owned());
                    };
                    if lparams.len() != 1 {
                        return Err(format!(
                            "`filter` lambda must take 1 parameter, found {}",
                            lparams.len()
                        ));
                    }
                    let mut inner = var_tys.clone();
                    inner.insert(lparams[0].clone(), elem_ty.clone());
                    let pred_ty = infer_kernel_expr_ty(body, &inner, models, generics, ir)?;
                    if pred_ty != LogicTy::Bool {
                        return Err(format!(
                            "`filter` predicate must return `bool`, found `{pred_ty:?}`"
                        ));
                    }
                    Ok(LogicTy::Seq(Box::new(elem_ty)))
                }
                "map" if args.len() == 1 => {
                    let elem_ty = match &rt {
                        LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                        _ => return Err(format!("`map` requires sequence, found `{rt:?}`")),
                    };
                    let FormalExpr::Lambda {
                        params: lparams,
                        body,
                    } = &args[0]
                    else {
                        return Err("`map` requires a lambda transform argument".to_owned());
                    };
                    if lparams.len() != 1 {
                        return Err(format!(
                            "`map` lambda must take 1 parameter, found {}",
                            lparams.len()
                        ));
                    }
                    let mut inner = var_tys.clone();
                    inner.insert(lparams[0].clone(), elem_ty);
                    let out_elem = infer_kernel_expr_ty(body, &inner, models, generics, ir)?;
                    Ok(LogicTy::Seq(Box::new(out_elem)))
                }
                _ => {
                    if let LogicTy::Adt { name: adt_name, .. } = &rt
                        && let Some(ir_mod) = ir
                        && let Some(func) = resolve_ir_method_for_kernel(ir_mod, adt_name, method)
                    {
                        let expected_non_self = (func.body.param_count as usize).saturating_sub(1);
                        if func.body.param_count as usize != args.len() + 1 {
                            return Err(format!(
                                "method `{adt_name}.{method}` arity mismatch: expected {expected_non_self}, got {}",
                                args.len()
                            ));
                        }
                        if let Some(self_ty_id) = func
                            .sig
                            .params
                            .first()
                            .copied()
                            .or_else(|| func.body.locals.first().map(|l| l.ty))
                        {
                            let self_param_ty = logic_ty_from_ir(ir_mod, self_ty_id);
                            if !is_call_arg_ty_compat(&rt, &self_param_ty, false, false) {
                                return Err(format!(
                                    "method `{adt_name}.{method}` receiver type mismatch: expected `{self_param_ty:?}`, found `{rt:?}`"
                                ));
                            }
                        }
                        for (ai, a) in args.iter().enumerate() {
                            let actual_ty = infer_kernel_expr_ty(a, var_tys, models, generics, ir)?;
                            if let Some(param_ty_id) = func
                                .sig
                                .params
                                .get(ai + 1)
                                .copied()
                                .or_else(|| func.body.locals.get(ai + 1).map(|l| l.ty))
                            {
                                let expected_ty = logic_ty_from_ir(ir_mod, param_ty_id);
                                check_formal_arg_ty_compat(
                                    a,
                                    &actual_ty,
                                    &expected_ty,
                                    false,
                                    var_tys,
                                    models,
                                    generics,
                                    ir,
                                )
                                .map_err(|detail| {
                                    format!(
                                        "method `{adt_name}.{method}` argument #{} type mismatch: {detail}",
                                        ai + 1
                                    )
                                })?;
                            }
                        }
                        return Ok(logic_ty_from_ir(ir_mod, func.sig.result));
                    }
                    Err(format!(
                        "unknown method `.{method}()` on type `{rt:?}` in proof/model expression"
                    ))
                }
            }
        }
        FormalExpr::Lambda { params, body } => {
            let mut inner = var_tys.clone();
            for p in params {
                inner.insert(p.clone(), LogicTy::Int(IntWidth::MathInt));
            }
            infer_kernel_expr_ty(body, &inner, models, generics, ir)
        }
        FormalExpr::Quant { var, ty, body, .. } => {
            let q_ty = resolve_kernel_ty(ty, generics, ir)?;
            let mut inner = var_tys.clone();
            inner.insert(var.clone(), q_ty);
            let bt = infer_kernel_expr_ty(body, &inner, models, generics, ir)?;
            if bt != LogicTy::Bool {
                return Err(format!("quantifier body must be `bool`, found `{bt:?}`"));
            }
            Ok(LogicTy::Bool)
        }
    }
}

/// Sound reflexivity check (Items 01, 02, 05 & §3.4):
/// ONLY closes a goal when:
/// 1. `norm_goal` is `Bool(true)` or `lhs == rhs` with identical normalized sides;
/// 2. Both `orig_goal` and `norm_goal` are well-typed under declared params + `ind_ctx`
///    (no unknown types, no undeclared identifiers, exact type match — NEVER `true + 1 == true + 1`);
/// 3. Pre-simplification Domain of Definition `D(orig_goal)` (via `domain_of_definition`) is
///    proved under current context (NEVER `x / 0 == x / 0` or `arr[999] == arr[999]`);
/// 4. Equality on the operand type is actually reflexive: for `f32`/`f64`, REJECTS `x == x`
///    unless `(not (fp.isNaN x))` is proved under current context!
#[allow(clippy::too_many_arguments)]
fn check_refl_sound(
    lemma_name: &str,
    orig_goal: &FormalExpr,
    norm_goal: &FormalExpr,
    params: &[(String, String)],
    local_hyps: &[FormalExpr],
    models: &BTreeMap<String, &ModelFnDecl>,
    ind_ctx: Option<&InductCtx>,
    kstate: &mut KernelStepState<'_>,
) -> Result<bool, KernelViolation> {
    let eq_sides = match norm_goal {
        FormalExpr::Bool(true) => None,
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs,
            rhs,
        } if lhs == rhs => Some((lhs.as_ref(), rhs.as_ref())),
        _ => return Ok(false),
    };

    // 1. Build typing environment from declared lemma params + active structural induction vars.
    let mut var_tys: BTreeMap<String, LogicTy> = BTreeMap::new();
    for (p, ty) in params {
        let lt = resolve_kernel_ty(ty, kstate.generics, kstate.ir).map_err(|err| {
            KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason: format!("`refl` rejected: invalid parameter type `{ty}`: {err}"),
            }
        })?;
        var_tys.insert(p.clone(), lt);
    }
    if let Some(ctx) = ind_ctx
        && let Some(ind_ty) = var_tys.get(&ctx.ind_var).cloned()
    {
        match &ind_ty {
            LogicTy::Seq(elem) | LogicTy::Array { elem, .. } => {
                var_tys.insert("head".to_owned(), (**elem).clone());
                var_tys.insert(ctx.tail_var.clone(), ind_ty);
            }
            _ => {
                var_tys.insert("head".to_owned(), LogicTy::Int(IntWidth::MathInt));
                var_tys.insert(ctx.tail_var.clone(), ind_ty);
            }
        }
    }

    // 2. Type-check BOTH unsimplified `orig_goal` AND `norm_goal`!
    let _orig_ty = infer_kernel_expr_ty(orig_goal, &var_tys, models, kstate.generics, kstate.ir)
        .map_err(|err| KernelViolation::K2DomainViolation {
            lemma: lemma_name.to_owned(),
            reason: format!("`refl` rejected ill-typed expression: {err}"),
        })?;
    let _norm_ty = infer_kernel_expr_ty(norm_goal, &var_tys, models, kstate.generics, kstate.ir)
        .map_err(|err| KernelViolation::K2DomainViolation {
            lemma: lemma_name.to_owned(),
            reason: format!("`refl` rejected ill-typed normalized expression: {err}"),
        })?;

    // 3. Check IEEE-754 floating-point non-reflexivity (Item 05): `NaN == NaN` is FALSE!
    if let Some((lhs, _rhs)) = eq_sides {
        let lhs_ty = infer_kernel_expr_ty(lhs, &var_tys, models, kstate.generics, kstate.ir)
            .map_err(|err| KernelViolation::K2DomainViolation {
                lemma: lemma_name.to_owned(),
                reason: format!("`refl` rejected ill-typed equality operand: {err}"),
            })?;
        if matches!(lhs_ty, LogicTy::Float(FloatWidth::F32 | FloatWidth::F64)) {
            // Check whether `(not (fp.isNaN lhs))` is provable under current `local_hyps`!
            match check_float_not_nan_under_hyps(
                lemma_name,
                params,
                kstate.generics,
                local_hyps,
                lhs,
                models,
                kstate.verified_recursive_models,
                kstate.ir,
                kstate.pointer_width,
                kstate.solver,
                kstate.strict,
            ) {
                Ok(()) => {}
                Err(true) => {
                    return Err(KernelViolation::K8PropertyRefuted {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`refl` refuted on IEEE float (`{lhs_ty:?}`): `x == x` is FALSE for NaN without `!is_nan(x)`"
                        ),
                    });
                }
                Err(false) => {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`refl` inconclusive on IEEE float (`{lhs_ty:?}`): could not verify `!is_nan(x)`"
                        ),
                    });
                }
            }
        }
    }

    // 4. Pre-simplification Domain of Definition `D(orig_goal)` MUST hold (Item 02 & P0-3)!
    if formal_has_partial_ops_or_model_domain(orig_goal, kstate.model_domains)
        || formal_has_partial_ops_or_model_domain(norm_goal, kstate.model_domains)
    {
        let pw = normalize_pointer_width(kstate.pointer_width);
        let mut var_intervals: BTreeMap<String, IntInterval> = BTreeMap::new();
        for (vname, vty) in &var_tys {
            if let LogicTy::Int(w) = vty
                && w.is_machine()
                && let Some(bounds) = w.bounds(pw)
            {
                var_intervals.insert(vname.clone(), bounds);
            }
        }
        let model_ret_intervals = model_ret_intervals_from_map(models, pw);
        let raw_call_dom = extract_model_call_domain_formal(
            orig_goal,
            models,
            &var_intervals,
            &model_ret_intervals,
            pw,
        );
        let has_partial_ops =
            formal_has_partial_ops_only(orig_goal) || formal_has_partial_ops_only(norm_goal);

        if raw_call_dom != FormalExpr::Bool(true) || has_partial_ops {
            let mut env = crate::verify::SymEnv {
                pointer_width: pw,
                ..crate::verify::SymEnv::default()
            };
            let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
            let mut range_hyps: Vec<String> = Vec::new();
            let mut uses_seq = false;
            let mut uses_fp_or_bv = false;
            for (vname, vty) in &var_tys {
                if matches!(vty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
                    uses_seq = true;
                }
                if matches!(vty, LogicTy::Float(_)) {
                    uses_fp_or_bv = true;
                }
                let sym = env.alloc_sym(vty.smt_sort(), vname.clone());
                if let Some(guard) = vty.range_guard_for_width(&sym, pw) {
                    range_hyps.push(guard);
                }
                bound_params.insert(vname.clone(), (sym, vty.clone()));
            }
            let empty_env = crate::verify::SymEnv {
                pointer_width: pw,
                ..crate::verify::SymEnv::default()
            };
            let empty_extra = BTreeMap::new();
            let mut qvar_counter = 0usize;
            let mut lower_dom_expr = |e: &FormalExpr| -> Result<LogicExpr, String> {
                let mut ctx = crate::expr::FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir: kstate.ir,
                    extra: &empty_extra,
                    contrib_deltas: None,
                    declared: &mut env.declared,
                    bound_vars: bound_params.clone(),
                    qvar_counter,
                    allow_standalone_idents: false,
                    // Safe: name binding & strict types were ALREADY checked in Step 2 above.
                    allow_uninterpreted_calls: true,
                };
                let logic = ctx.lower_to_logic(e).map_err(|err| err.into_string())?;
                qvar_counter = ctx.qvar_counter;
                Ok(logic)
            };

            let mut goal_dom = LogicExpr::Bool(true);
            if raw_call_dom != FormalExpr::Bool(true) {
                let unfolded_cd =
                    unfold_smt_models(&raw_call_dom, models, kstate.verified_recursive_models);
                let cd_logic = lower_dom_expr(&unfolded_cd).map_err(|reason| {
                    KernelViolation::K2DomainViolation {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`refl` rejected: cannot verify model call-site domain D(e): {reason}"
                        ),
                    }
                })?;
                goal_dom = conjoin_domain(goal_dom, cd_logic);
            }
            if has_partial_ops {
                let unfolded_orig =
                    unfold_smt_models(orig_goal, models, kstate.verified_recursive_models);
                let orig_logic = lower_dom_expr(&unfolded_orig).map_err(|reason| {
                    KernelViolation::K2DomainViolation {
                        lemma: lemma_name.to_owned(),
                        reason: format!(
                            "`refl` rejected: cannot verify pre-simplification domain D(e): {reason}"
                        ),
                    }
                })?;
                let mut dom_env = DomainEnv::with_pointer_width(pw);
                for (mname, (mparams, mdom)) in kstate.model_domains {
                    dom_env.register_callee_domain(mname.clone(), mparams.clone(), mdom.clone());
                }
                goal_dom = conjoin_domain(goal_dom, domain_of_definition(&orig_logic, &dom_env));
            }

            if !is_trivially_true(&goal_dom) {
                let mut hyps = range_hyps;
                for h in local_hyps {
                    let uh = unfold_smt_models(h, models, kstate.verified_recursive_models);
                    if let Ok(hl) = lower_dom_expr(&uh) {
                        hyps.push(hl.emit_smt_for_width(pw));
                    }
                }
                let dom_smt = goal_dom.emit_smt_for_width(pw);
                let logic = if dom_smt.contains("(forall ")
                    || dom_smt.contains("(exists ")
                    || dom_smt.contains("fp.")
                    || uses_fp_or_bv
                    || hyps
                        .iter()
                        .any(|h| h.contains("(forall ") || h.contains("fp."))
                {
                    "ALL"
                } else if dom_smt.contains("seq.")
                    || uses_seq
                    || hyps.iter().any(|h| h.contains("seq."))
                    || env.declared.values().any(|s| s.contains("Seq"))
                {
                    "QF_SLIA"
                } else {
                    "QF_LIA"
                };
                let dom_vc = SmtVc {
                    name: format!("{lemma_name}::refl::domain"),
                    logic: logic.to_owned(),
                    declarations: env.declarations(),
                    hypotheses: hyps,
                    conclusion: dom_smt,
                    allow_vacuous: false,
                };
                let res = check_vc(&dom_vc, kstate.solver, kstate.strict);
                if !res.is_proved(kstate.strict) {
                    return Err(KernelViolation::K2DomainViolation {
                        lemma: lemma_name.to_owned(),
                        reason: "`refl` rejected: pre-simplification domain of definition D(lhs) ∧ D(rhs) failed (e.g., div/mod by zero, out-of-bounds index, or out-of-range `#model` argument)".to_owned(),
                    });
                }
                if res.alethe_report.is_some() {
                    kstate.used_smt_alethe = true;
                } else {
                    kstate.used_smt_trusted = true;
                }
            }
        }
    }

    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn check_float_not_nan_under_hyps(
    lemma_name: &str,
    params: &[(String, String)],
    generics: &[String],
    local_hyps: &[FormalExpr],
    lhs: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive: &BTreeSet<String>,
    ir: Option<&IrModule>,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
) -> Result<(), bool> {
    let pw = normalize_pointer_width(pointer_width);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut hyps = Vec::new();
    for (p, ty) in params {
        let Ok(lt) = resolve_kernel_ty(ty, generics, ir) else {
            return Err(false);
        };
        let sym = env.alloc_sym(lt.smt_sort(), p.clone());
        if let Some(guard) = lt.range_guard_for_width(&sym, pw) {
            hyps.push(guard);
        }
        bound_params.insert(p.clone(), (sym, lt));
    }
    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut qvar_counter = 0usize;
    let mut lower = |e: &FormalExpr| -> Option<LogicExpr> {
        let u = unfold_smt_models(e, models, verified_recursive);
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: bound_params.clone(),
            qvar_counter,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let l = ctx.lower_to_logic(&u).ok()?;
        qvar_counter = ctx.qvar_counter;
        Some(l)
    };
    let Some(lhs_logic) = lower(lhs) else {
        return Err(false);
    };
    for h in local_hyps {
        let Some(hl) = lower(h) else {
            return Err(false);
        };
        hyps.push(hl.emit_smt_for_width(pw));
    }
    let concl = format!("(not (fp.isNaN {}))", lhs_logic.emit_smt_for_width(pw));
    let vc = SmtVc {
        name: format!("{lemma_name}::float_not_nan"),
        logic: "ALL".to_owned(),
        declarations: env.declarations(),
        hypotheses: hyps,
        conclusion: concl,
        allow_vacuous: false,
    };
    let res = check_vc(&vc, solver, strict);
    if res.is_proved(strict) {
        Ok(())
    } else {
        Err(res.failure_kind().is_genuine_property_rejection())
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

/// Evaluates pure, total constant subexpressions (using exact arbitrary-precision `FormalInt`).
/// Never folds division/modulo by zero or any potentially partial operation.
fn fold_const_formal(e: &FormalExpr) -> FormalExpr {
    match e {
        FormalExpr::Unary { op, expr } => {
            let inner = fold_const_formal(expr);
            match (op, &inner) {
                (FormalUnOp::Not, FormalExpr::Bool(b)) => FormalExpr::Bool(!b),
                (FormalUnOp::Neg, FormalExpr::Int(v)) => FormalExpr::Int(v.negate()),
                _ => FormalExpr::Unary {
                    op: *op,
                    expr: Box::new(inner),
                },
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = fold_const_formal(lhs);
            let r = fold_const_formal(rhs);
            match (op, &l, &r) {
                (FormalBinOp::Add, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Int(a.add(b))
                }
                (FormalBinOp::Sub, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Int(a.sub(b))
                }
                (FormalBinOp::Mul, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Int(a.mul(b))
                }
                (FormalBinOp::Eq, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a == b)
                }
                (FormalBinOp::Ne, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a != b)
                }
                (FormalBinOp::Lt, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a < b)
                }
                (FormalBinOp::Le, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a <= b)
                }
                (FormalBinOp::Gt, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a > b)
                }
                (FormalBinOp::Ge, FormalExpr::Int(a), FormalExpr::Int(b)) => {
                    FormalExpr::Bool(a >= b)
                }
                (FormalBinOp::Eq, FormalExpr::Bool(a), FormalExpr::Bool(b)) => {
                    FormalExpr::Bool(a == b)
                }
                (FormalBinOp::Ne, FormalExpr::Bool(a), FormalExpr::Bool(b)) => {
                    FormalExpr::Bool(a != b)
                }
                (FormalBinOp::And, FormalExpr::Bool(false), _) => FormalExpr::Bool(false),
                (FormalBinOp::And, FormalExpr::Bool(true), _) => r,
                (FormalBinOp::Or, FormalExpr::Bool(true), _) => FormalExpr::Bool(true),
                (FormalBinOp::Or, FormalExpr::Bool(false), _) => r,
                (FormalBinOp::Implies, FormalExpr::Bool(false), _) => FormalExpr::Bool(true),
                (FormalBinOp::Implies, FormalExpr::Bool(true), _) => r,
                (FormalBinOp::Iff, FormalExpr::Bool(a), FormalExpr::Bool(b)) => {
                    FormalExpr::Bool(a == b)
                }
                _ => FormalExpr::Binary {
                    op: *op,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                },
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = fold_const_formal(cond);
            match c {
                FormalExpr::Bool(true) => fold_const_formal(then_br),
                FormalExpr::Bool(false) => fold_const_formal(else_br),
                _ => FormalExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(fold_const_formal(then_br)),
                    else_br: Box::new(fold_const_formal(else_br)),
                },
            }
        }
        other => other.clone(),
    }
}

fn is_concrete_formal_value(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Int(_) | FormalExpr::Bool(_) | FormalExpr::EmptySeq => true,
        FormalExpr::ListLit(xs) => xs.iter().all(is_concrete_formal_value),
        _ => false,
    }
}

/// Normalizes sequence/filter/map/concat/model expressions under:
/// - `[] ++ y = y`, `x ++ [] = x`, `(a ++ b) ++ c = a ++ (b ++ c)`
/// - `[].filter(p) = []`, `[].map(f) = []`
/// - `([h] ++ t).filter(p) = (if p(h) { [h] } else { [] }) ++ t.filter(p)`
/// - `([h] ++ t).map(f) = [f(h)] ++ t.map(f)`
/// - `(x ++ y).map(f) = x.map(f) ++ y.map(f)`
/// - `#model fn` unfolding (bounded depth; verified recursive models unfold only on concrete args)
/// - Strict sub-term IH rewrite when `ind_ctx` is active!
fn normalize_expr_with_wf(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive_models: &BTreeSet<String>,
    bool_assumptions: &BTreeMap<String, bool>,
    ind_ctx: Option<&InductCtx>,
) -> FormalExpr {
    let mut cur = e.clone();
    for _ in 0..24 {
        let next = normalize_once_with_wf(
            &cur,
            models,
            verified_recursive_models,
            bool_assumptions,
            ind_ctx,
        );
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

#[allow(dead_code)]
fn normalize_expr(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    bool_assumptions: &BTreeMap<String, bool>,
    ind_ctx: Option<&InductCtx>,
) -> FormalExpr {
    let empty_wf = BTreeSet::new();
    normalize_expr_with_wf(e, models, &empty_wf, bool_assumptions, ind_ctx)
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
        | FormalExpr::Cast { expr, .. }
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

fn normalize_once_with_wf(
    e: &FormalExpr,
    models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive_models: &BTreeSet<String>,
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
            let l = normalize_once_with_wf(
                lhs,
                models,
                verified_recursive_models,
                bool_assumptions,
                ind_ctx,
            );
            let r = normalize_once_with_wf(
                rhs,
                models,
                verified_recursive_models,
                bool_assumptions,
                ind_ctx,
            );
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
            fold_const_formal(&FormalExpr::Binary {
                op: *op,
                lhs: Box::new(l),
                rhs: Box::new(r),
            })
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = normalize_once_with_wf(
                cond,
                models,
                verified_recursive_models,
                bool_assumptions,
                ind_ctx,
            );
            match c {
                FormalExpr::Bool(true) => normalize_once_with_wf(
                    then_br,
                    models,
                    verified_recursive_models,
                    bool_assumptions,
                    ind_ctx,
                ),
                FormalExpr::Bool(false) => normalize_once_with_wf(
                    else_br,
                    models,
                    verified_recursive_models,
                    bool_assumptions,
                    ind_ctx,
                ),
                _ => FormalExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(normalize_once_with_wf(
                        then_br,
                        models,
                        verified_recursive_models,
                        bool_assumptions,
                        ind_ctx,
                    )),
                    else_br: Box::new(normalize_once_with_wf(
                        else_br,
                        models,
                        verified_recursive_models,
                        bool_assumptions,
                        ind_ctx,
                    )),
                },
            }
        }
        FormalExpr::Call { callee, args } => {
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| {
                    normalize_once_with_wf(
                        a,
                        models,
                        verified_recursive_models,
                        bool_assumptions,
                        ind_ctx,
                    )
                })
                .collect();
            // Unfold `#model fn` ONLY when safe:
            // - For non-recursive models: when arg0 is concrete seq (`[]`, `[h]`, `[h] ++ t`)
            //   so `wanted(tail ++ b, q)` stays folded and matches the strict sub-term IH,
            //   or when all args are concrete constants.
            // - For verified well-founded recursive models: ONLY when all args are concrete
            //   constants (or concrete seq head) so concrete evaluation (`even(4) == true`)
            //   terminates cleanly without infinite symbolic unfolding.
            if let Some(md) = models.get(callee)
                && let Some(body) = &md.body
                && md.params.len() == nargs.len()
            {
                let first_is_seq_ctor = nargs.first().is_some_and(|a0| {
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
                let all_concrete = !nargs.is_empty() && nargs.iter().all(is_concrete_formal_value);
                let should_unfold = if verified_recursive_models.contains(callee) {
                    all_concrete
                } else {
                    first_is_seq_ctor
                        || all_concrete
                        || (ind_ctx.is_none()
                            && bool_assumptions.is_empty()
                            && !expr_has_lambda(body))
                };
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
            let recv = normalize_once_with_wf(
                receiver,
                models,
                verified_recursive_models,
                bool_assumptions,
                ind_ctx,
            );
            let nargs: Vec<FormalExpr> = args
                .iter()
                .map(|a| {
                    normalize_once_with_wf(
                        a,
                        models,
                        verified_recursive_models,
                        bool_assumptions,
                        ind_ctx,
                    )
                })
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
            let inner = normalize_once_with_wf(
                expr,
                models,
                verified_recursive_models,
                bool_assumptions,
                ind_ctx,
            );
            fold_const_formal(&FormalExpr::Unary {
                op: *op,
                expr: Box::new(inner),
            })
        }
        other => other.clone(),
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

fn collect_proof_step_expr_call_deps(
    steps: &[ProofStep],
    known: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
    for s in steps {
        match s {
            ProofStep::Apply { args, .. } | ProofStep::UseIh { args } => {
                for a in args {
                    collect_expr_call_deps(a, known, out);
                }
            }
            ProofStep::Have { prop, by, .. } => {
                collect_expr_call_deps(prop, known, out);
                collect_proof_step_expr_call_deps(by, known, out);
            }
            ProofStep::Assert(prop) | ProofStep::Consume(prop) => {
                collect_expr_call_deps(prop, known, out);
            }
            ProofStep::Cases { expr, branches } => {
                collect_expr_call_deps(expr, known, out);
                for (_, bs) in branches {
                    collect_proof_step_expr_call_deps(bs, known, out);
                }
            }
            ProofStep::Calc(terms) => {
                for t in terms {
                    collect_expr_call_deps(t, known, out);
                }
            }
            ProofStep::Induct { base, step, .. } => {
                collect_proof_step_expr_call_deps(base, known, out);
                collect_proof_step_expr_call_deps(step, known, out);
            }
            ProofStep::Refl | ProofStep::Smt | ProofStep::Rw { .. } => {}
        }
    }
}

pub(crate) fn collect_expr_call_deps(
    expr: &FormalExpr,
    known: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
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
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => collect_expr_call_deps(expr, known, out),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_expr_call_deps(cond, known, out);
            collect_expr_call_deps(then_br, known, out);
            collect_expr_call_deps(else_br, known, out);
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_expr_call_deps(x, known, out);
            }
        }
        FormalExpr::Index { base, index } => {
            collect_expr_call_deps(base, known, out);
            collect_expr_call_deps(index, known, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_expr_call_deps(base, known, out);
            if let Some(s) = start {
                collect_expr_call_deps(s, known, out);
            }
            if let Some(en) = end {
                collect_expr_call_deps(en, known, out);
            }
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

/// Deterministic Tarjan's strongly connected components algorithm.
/// For a dependency graph where `u -> v` means "`u` depends on `v`", returns SCCs in
/// reverse topological order (dependencies BEFORE dependents).
pub(crate) fn tarjan_sccs(
    nodes: &[String],
    edges: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Vec<String>> {
    struct State<'a> {
        edges: &'a BTreeMap<String, BTreeSet<String>>,
        index: usize,
        indices: BTreeMap<String, usize>,
        lowlink: BTreeMap<String, usize>,
        on_stack: BTreeSet<String>,
        stack: Vec<String>,
        sccs: Vec<Vec<String>>,
    }

    fn strongconnect(v: &str, st: &mut State<'_>) {
        let v_idx = st.index;
        st.index += 1;
        st.indices.insert(v.to_owned(), v_idx);
        st.lowlink.insert(v.to_owned(), v_idx);
        st.stack.push(v.to_owned());
        st.on_stack.insert(v.to_owned());

        let neighbors: Vec<String> = st
            .edges
            .get(v)
            .map(|ns| ns.iter().cloned().collect())
            .unwrap_or_default();
        for w in neighbors {
            if !st.indices.contains_key(&w) {
                strongconnect(&w, st);
                let w_low = st.lowlink[&w];
                if let Some(v_low) = st.lowlink.get_mut(v)
                    && w_low < *v_low
                {
                    *v_low = w_low;
                }
            } else if st.on_stack.contains(&w) {
                let w_idx = st.indices[&w];
                if let Some(v_low) = st.lowlink.get_mut(v)
                    && w_idx < *v_low
                {
                    *v_low = w_idx;
                }
            }
        }

        if st.lowlink[v] == st.indices[v] {
            let mut comp = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                let done = w == v;
                comp.push(w);
                if done {
                    break;
                }
            }
            comp.sort();
            st.sccs.push(comp);
        }
    }

    let mut st = State {
        edges,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        on_stack: BTreeSet::new(),
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for node in nodes {
        if !st.indices.contains_key(node) {
            strongconnect(node, &mut st);
        }
    }
    st.sccs
}

pub(crate) fn is_cyclic_scc(scc: &[String], edges: &BTreeMap<String, BTreeSet<String>>) -> bool {
    if scc.len() > 1 {
        return true;
    }
    if let Some(only) = scc.first() {
        return edges.get(only).is_some_and(|ns| ns.contains(only));
    }
    false
}

/// Recursive call site extracted from a `#model` body together with its path guards.
#[derive(Clone, Debug)]
struct ModelCallSite {
    caller: String,
    callee: String,
    args: Vec<FormalExpr>,
    guards: Vec<FormalExpr>,
}

fn collect_model_call_sites(
    caller: &str,
    expr: &FormalExpr,
    scc_set: &BTreeSet<String>,
    guards: &mut Vec<FormalExpr>,
    out: &mut Vec<ModelCallSite>,
) {
    match expr {
        FormalExpr::Call { callee, args } => {
            for a in args {
                collect_model_call_sites(caller, a, scc_set, guards, out);
            }
            if scc_set.contains(callee) {
                out.push(ModelCallSite {
                    caller: caller.to_owned(),
                    callee: callee.clone(),
                    args: args.clone(),
                    guards: guards.clone(),
                });
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_model_call_sites(caller, cond, scc_set, guards, out);
            guards.push(cond.as_ref().clone());
            collect_model_call_sites(caller, then_br, scc_set, guards, out);
            guards.pop();
            guards.push(FormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: cond.clone(),
            });
            collect_model_call_sites(caller, else_br, scc_set, guards, out);
            guards.pop();
        }
        FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs,
            rhs,
        }
        | FormalExpr::Binary {
            op: FormalBinOp::Implies,
            lhs,
            rhs,
        } => {
            collect_model_call_sites(caller, lhs, scc_set, guards, out);
            guards.push(lhs.as_ref().clone());
            collect_model_call_sites(caller, rhs, scc_set, guards, out);
            guards.pop();
        }
        FormalExpr::Binary {
            op: FormalBinOp::Or,
            lhs,
            rhs,
        } => {
            collect_model_call_sites(caller, lhs, scc_set, guards, out);
            guards.push(FormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: lhs.clone(),
            });
            collect_model_call_sites(caller, rhs, scc_set, guards, out);
            guards.pop();
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_model_call_sites(caller, lhs, scc_set, guards, out);
            collect_model_call_sites(caller, rhs, scc_set, guards, out);
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => {
            collect_model_call_sites(caller, expr, scc_set, guards, out);
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_model_call_sites(caller, receiver, scc_set, guards, out);
            for a in args {
                collect_model_call_sites(caller, a, scc_set, guards, out);
            }
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_model_call_sites(caller, x, scc_set, guards, out);
            }
        }
        FormalExpr::Index { base, index } => {
            collect_model_call_sites(caller, base, scc_set, guards, out);
            collect_model_call_sites(caller, index, scc_set, guards, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_model_call_sites(caller, base, scc_set, guards, out);
            if let Some(s) = start {
                collect_model_call_sites(caller, s, scc_set, guards, out);
            }
            if let Some(en) = end {
                collect_model_call_sites(caller, en, scc_set, guards, out);
            }
        }
        _ => {}
    }
}

/// Candidate natural-number / integer measures synthesized for a `#model fn` in a cyclic SCC.
fn candidate_model_measures(md: &ModelFnDecl, ir_mod: Option<&IrModule>) -> Vec<FormalExpr> {
    let mut out = Vec::new();
    for (pname, pty) in &md.params {
        if let Ok(lty) = resolve_kernel_ty(pty, &md.generics, ir_mod) {
            match lty {
                LogicTy::Int(_) => {
                    out.push(FormalExpr::Ident(pname.clone()));
                }
                LogicTy::Seq(_) | LogicTy::Array { .. } => {
                    out.push(FormalExpr::MethodCall {
                        receiver: Box::new(FormalExpr::Ident(pname.clone())),
                        method: "len".to_owned(),
                        args: Vec::new(),
                    });
                }
                _ => {}
            }
        }
    }
    out
}

/// Checks if a single formula holds for a `#model` termination proof obligation under
/// `caller`'s typed parameters and path guards.
#[allow(clippy::too_many_arguments)]
fn check_model_wf_smt(
    tag: &str,
    caller: &ModelFnDecl,
    guards: &[FormalExpr],
    goal: &FormalExpr,
    safe_models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive_models: &BTreeSet<String>,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
    check_domain: bool,
) -> bool {
    let Ok(built) = build_lemma_smt_vc_typed(
        tag,
        &caller.params,
        &caller.generics,
        guards,
        goal,
        safe_models,
        verified_recursive_models,
        model_domains,
        ir_mod,
        pw,
        true,
    ) else {
        return false;
    };
    if check_domain
        && let Some(dom_vc) = &built.domain_vc
        && !check_vc(dom_vc, solver, strict).is_proved(strict)
    {
        return false;
    }
    check_vc(&built.vc, solver, strict).is_proved(strict)
}

/// Verifies whether a cyclic SCC of `#model` functions has a sound well-founded measure
/// `(M_f, rank(f))` with call-site domain legality `D(args)` and callee machine-type bounds.
#[allow(clippy::too_many_arguments)]
fn verify_model_scc_well_founded(
    scc: &[String],
    all_models: &BTreeMap<String, &ModelFnDecl>,
    safe_models: &BTreeMap<String, &ModelFnDecl>,
    verified_recursive_models: &BTreeSet<String>,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<(), String> {
    let scc_set: BTreeSet<String> = scc.iter().cloned().collect();
    let mut call_sites: Vec<ModelCallSite> = Vec::new();
    for name in scc {
        let Some(md) = all_models.get(name) else {
            return Err(format!("missing `#model` declaration for `{name}`"));
        };
        let Some(body) = &md.body else {
            return Err(format!("cyclic `#model` `{name}` has no body"));
        };
        let mut guards = Vec::new();
        collect_model_call_sites(name, body, &scc_set, &mut guards, &mut call_sites);
    }

    if call_sites.is_empty() {
        return Err("cyclic `#model` SCC has no inspectable recursive call sites".to_owned());
    }

    // Step 1: Verify arity, call-site domain legality `D(args)`, and callee parameter machine-type bounds
    // for EVERY intra-SCC call site BEFORE accepting any termination measure!
    for (idx, cs) in call_sites.iter().enumerate() {
        let caller = all_models[&cs.caller];
        let callee = all_models[&cs.callee];
        if cs.args.len() != callee.params.len() {
            return Err(format!(
                "recursive call `{} -> {}` has {} args, expected {}",
                cs.caller,
                cs.callee,
                cs.args.len(),
                callee.params.len()
            ));
        }
        // Check `D(arg)` and callee machine integer bounds for each argument.
        for (arg_i, (arg, (_, pty))) in cs.args.iter().zip(&callee.params).enumerate() {
            let tag = format!("model_wf::{}::call{}_arg{}", cs.caller, idx, arg_i);
            let trivial_eq = FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(arg.clone()),
                rhs: Box::new(arg.clone()),
            };
            if let Ok(built) = build_lemma_smt_vc_typed(
                &tag,
                &caller.params,
                &caller.generics,
                &cs.guards,
                &trivial_eq,
                safe_models,
                verified_recursive_models,
                model_domains,
                ir_mod,
                pw,
                true,
            ) {
                if let Some(dom_vc) = &built.domain_vc
                    && !check_vc(dom_vc, solver, strict).is_proved(strict)
                {
                    return Err(format!(
                        "recursive call `{} -> {}` argument #{} fails call-site domain of definition D(arg)",
                        cs.caller,
                        cs.callee,
                        arg_i + 1
                    ));
                }
            } else {
                return Err(format!(
                    "recursive call `{} -> {}` argument #{} could not be lowered for domain verification",
                    cs.caller,
                    cs.callee,
                    arg_i + 1
                ));
            }
            // If callee param is a machine integer type, verify argument is in callee's exact range!
            if let Ok(LogicTy::Int(w)) = resolve_kernel_ty(pty, &callee.generics, ir_mod)
                && let Some((min_v, max_v)) = w.bounds(pw)
            {
                let range_goal = FormalExpr::Binary {
                    op: FormalBinOp::And,
                    lhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(FormalExpr::Int(min_v)),
                        rhs: Box::new(arg.clone()),
                    }),
                    rhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(arg.clone()),
                        rhs: Box::new(FormalExpr::Int(max_v)),
                    }),
                };
                let btag = format!("model_wf::{}::call{}_bounds{}", cs.caller, idx, arg_i);
                if !check_model_wf_smt(
                    &btag,
                    caller,
                    &cs.guards,
                    &range_goal,
                    safe_models,
                    verified_recursive_models,
                    model_domains,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                    true,
                ) {
                    return Err(format!(
                        "recursive call `{} -> {}` argument #{} may violate callee `{}` domain bounds",
                        cs.caller,
                        cs.callee,
                        arg_i + 1,
                        pty
                    ));
                }
            }
        }
    }

    // Step 2: Synthesize candidate well-founded integer measures for each `#model` in the SCC.
    let mut per_fn_candidates: Vec<Vec<FormalExpr>> = Vec::with_capacity(scc.len());
    for name in scc {
        let cands = candidate_model_measures(all_models[name], ir_mod);
        if cands.is_empty() {
            return Err(format!(
                "recursive `#model` `{name}` has no well-founded decreasing integer/sequence parameter"
            ));
        }
        per_fn_candidates.push(cands);
    }

    // Build bounded list of candidate assignments `{ fn_name -> measure_expr }` (cap at 32).
    let mut assignments: Vec<BTreeMap<String, FormalExpr>> = Vec::new();
    let min_cands = per_fn_candidates.iter().map(Vec::len).min().unwrap_or(0);
    for aligned_idx in 0..min_cands {
        let mut assign = BTreeMap::new();
        for (name, cands) in scc.iter().zip(&per_fn_candidates) {
            assign.insert(name.clone(), cands[aligned_idx].clone());
        }
        assignments.push(assign);
    }
    fn enum_combos(
        idx: usize,
        scc: &[String],
        per_fn: &[Vec<FormalExpr>],
        cur: &mut BTreeMap<String, FormalExpr>,
        out: &mut Vec<BTreeMap<String, FormalExpr>>,
    ) {
        if out.len() >= 32 {
            return;
        }
        if idx == scc.len() {
            if !out.contains(cur) {
                out.push(cur.clone());
            }
            return;
        }
        for c in &per_fn[idx] {
            cur.insert(scc[idx].clone(), c.clone());
            enum_combos(idx + 1, scc, per_fn, cur, out);
            if out.len() >= 32 {
                return;
            }
        }
    }
    let mut cur_assign = BTreeMap::new();
    enum_combos(
        0,
        scc,
        &per_fn_candidates,
        &mut cur_assign,
        &mut assignments,
    );

    // Step 3: Test each candidate measure assignment.
    for assign in &assignments {
        let mut all_ok = true;
        let mut non_strict_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for name in scc {
            non_strict_edges.insert(name.clone(), BTreeSet::new());
        }

        for (idx, cs) in call_sites.iter().enumerate() {
            let caller = all_models[&cs.caller];
            let callee = all_models[&cs.callee];
            let caller_m = &assign[&cs.caller];
            let mut sub_env = BTreeMap::new();
            for ((pname, _), arg) in callee.params.iter().zip(&cs.args) {
                sub_env.insert(pname.clone(), arg.clone());
            }
            let callee_m = subst_simultaneous(&assign[&cs.callee], &sub_env);

            // Well-foundedness: both `0 <= callee_m` and `0 <= caller_m` must hold at call site!
            let nonneg_goal = FormalExpr::Binary {
                op: FormalBinOp::And,
                lhs: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Le,
                    lhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                    rhs: Box::new(callee_m.clone()),
                }),
                rhs: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::Le,
                    lhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                    rhs: Box::new(caller_m.clone()),
                }),
            };
            let nntag = format!("model_wf::{}::call{}_nonneg", cs.caller, idx);
            if !check_model_wf_smt(
                &nntag,
                caller,
                &cs.guards,
                &nonneg_goal,
                safe_models,
                verified_recursive_models,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
                true,
            ) {
                all_ok = false;
                break;
            }

            // Strict decrease: `callee_m < caller_m`.
            let strict_goal = FormalExpr::Binary {
                op: FormalBinOp::Lt,
                lhs: Box::new(callee_m.clone()),
                rhs: Box::new(caller_m.clone()),
            };
            let stag = format!("model_wf::{}::call{}_strict", cs.caller, idx);
            if check_model_wf_smt(
                &stag,
                caller,
                &cs.guards,
                &strict_goal,
                safe_models,
                verified_recursive_models,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
                true,
            ) {
                continue;
            }

            // Non-strict decrease `callee_m <= caller_m` (only valid if non-strict graph is acyclic).
            if cs.caller == cs.callee {
                all_ok = false;
                break;
            }
            let le_goal = FormalExpr::Binary {
                op: FormalBinOp::Le,
                lhs: Box::new(callee_m),
                rhs: Box::new(caller_m.clone()),
            };
            let ltag = format!("model_wf::{}::call{}_le", cs.caller, idx);
            if check_model_wf_smt(
                &ltag,
                caller,
                &cs.guards,
                &le_goal,
                safe_models,
                verified_recursive_models,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
                true,
            ) {
                non_strict_edges
                    .entry(cs.caller.clone())
                    .or_default()
                    .insert(cs.callee.clone());
            } else {
                all_ok = false;
                break;
            }
        }

        if all_ok {
            let ns_sccs = tarjan_sccs(scc, &non_strict_edges);
            let has_non_strict_cycle = ns_sccs.iter().any(|c| is_cyclic_scc(c, &non_strict_edges));
            if !has_non_strict_cycle {
                return Ok(());
            }
        }
    }

    Err(format!(
        "no well-founded decreasing measure found for recursive `#model` SCC [{}] (every recursive call must strictly decrease a non-negative measure or lexicographic rank and satisfy call-site domains)",
        scc.join(", ")
    ))
}

/// Checks pre-simplification `D(expr)` via SMT under `var_tys` machine range bounds, returning
/// `Ok(Some((param_syms, d_expr)))` when `D(expr)` is non-trivial and verified, `Ok(None)` when
/// trivially true, or `Err(reason)` when `D(expr)` fails (e.g. `x / 0` or unguarded `x / y`).
#[allow(clippy::too_many_arguments)]
fn check_expr_pre_simp_domain_under_vars(
    tag: &str,
    ordered_vars: &[(String, LogicTy)],
    expr: &FormalExpr,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<Option<(Vec<String>, LogicExpr)>, String> {
    if !formal_has_partial_ops_or_model_domain(expr, model_domains) {
        return Ok(None);
    }
    let pw = normalize_pointer_width(pw);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut param_syms: Vec<String> = Vec::with_capacity(ordered_vars.len());
    let mut range_hyps: Vec<String> = Vec::new();
    let mut uses_seq = false;
    let mut uses_fp_or_bv = false;

    for (pname, logic_ty) in ordered_vars {
        if matches!(logic_ty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
            uses_seq = true;
        }
        if matches!(logic_ty, LogicTy::Float(_)) {
            uses_fp_or_bv = true;
        }
        let sym = env.alloc_sym(logic_ty.smt_sort(), pname.clone());
        if let Some(guard) = logic_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        param_syms.push(sym.clone());
        bound_params.insert(pname.clone(), (sym, logic_ty.clone()));
    }

    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut ctx = crate::expr::FormalEvalCtx {
        cur: &empty_env,
        entry: &empty_env,
        func: None,
        ir: ir_mod,
        extra: &empty_extra,
        contrib_deltas: None,
        declared: &mut env.declared,
        bound_vars: bound_params,
        qvar_counter: 0,
        allow_standalone_idents: false,
        // Safe: name binding, arity, and typing were ALREADY verified by `infer_kernel_expr_ty`!
        allow_uninterpreted_calls: true,
    };
    let body_logic = ctx.lower_to_logic(expr).map_err(|err| {
        format!(
            "failed lowering `#model` body for domain check: {}",
            err.into_string()
        )
    })?;

    let mut dom_env = DomainEnv::with_pointer_width(pw);
    for (mname, (mparams, mdom)) in model_domains {
        dom_env.register_callee_domain(mname.clone(), mparams.clone(), mdom.clone());
    }
    let d_body = domain_of_definition(&body_logic, &dom_env);
    if is_trivially_true(&d_body) {
        return Ok(None);
    }

    let dom_smt = d_body.emit_smt_for_width(pw);
    let logic = if dom_smt.contains("(forall ")
        || dom_smt.contains("(exists ")
        || dom_smt.contains("fp.")
        || uses_fp_or_bv
        || range_hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("fp."))
    {
        "ALL"
    } else if dom_smt.contains("seq.")
        || uses_seq
        || env.declared.values().any(|s| s.contains("Seq"))
    {
        "QF_SLIA"
    } else {
        "QF_LIA"
    };
    let vc = SmtVc {
        name: format!("{tag}::body_domain"),
        logic: logic.to_owned(),
        declarations: env.declarations(),
        hypotheses: range_hyps,
        conclusion: dom_smt,
        allow_vacuous: false,
    };
    let res = check_vc(&vc, solver, strict);
    if !res.is_proved(strict) {
        return Err(
            "pre-simplification domain of definition `D(body)` failed (undefined operation such as div/mod by zero, out-of-bounds index, shift overflow, or invalid cast)".to_owned(),
        );
    }
    Ok(Some((param_syms, d_body)))
}

/// Recursively verifies pre-simplification `D(...)` inside higher-order lambda bodies
/// (e.g. `xs.map(x => x / 0)` or `xs.filter(x => 10 / x > 0)`) of a `#model` declaration.
#[allow(clippy::too_many_arguments)]
fn check_model_lambda_domains(
    model_name: &str,
    expr: &FormalExpr,
    ordered_vars: &[(String, LogicTy)],
    var_tys: &BTreeMap<String, LogicTy>,
    all_models: &BTreeMap<String, &ModelFnDecl>,
    generics: &[String],
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<(), String> {
    if !expr_has_lambda(expr) {
        let _ = check_expr_pre_simp_domain_under_vars(
            model_name,
            ordered_vars,
            expr,
            model_domains,
            ir_mod,
            solver,
            strict,
            pw,
        )?;
        return Ok(());
    }
    match expr {
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if matches!(method.as_str(), "filter" | "map") && args.len() == 1 => {
            check_model_lambda_domains(
                model_name,
                receiver,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )?;
            let recv_ty = infer_kernel_expr_ty(receiver, var_tys, all_models, generics, ir_mod)?;
            let elem_ty = match recv_ty {
                LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => *e,
                _ => return Err(format!("`{method}` requires sequence receiver")),
            };
            if let FormalExpr::Lambda { params, body } = &args[0] {
                let mut inner_ordered = ordered_vars.to_vec();
                let mut inner_map = var_tys.clone();
                for lp in params {
                    inner_ordered.retain(|(k, _)| k != lp);
                    inner_ordered.push((lp.clone(), elem_ty.clone()));
                    inner_map.insert(lp.clone(), elem_ty.clone());
                }
                check_model_lambda_domains(
                    model_name,
                    body,
                    &inner_ordered,
                    &inner_map,
                    all_models,
                    generics,
                    model_domains,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                )?;
            }
            Ok(())
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            check_model_lambda_domains(
                model_name,
                lhs,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )?;
            check_model_lambda_domains(
                model_name,
                rhs,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )
        }
        FormalExpr::Unary { expr: inner, .. }
        | FormalExpr::Field { base: inner, .. }
        | FormalExpr::Deref(inner)
        | FormalExpr::Cast { expr: inner, .. }
        | FormalExpr::Old(inner)
        | FormalExpr::Final(inner)
        | FormalExpr::Contribution(inner) => check_model_lambda_domains(
            model_name,
            inner,
            ordered_vars,
            var_tys,
            all_models,
            generics,
            model_domains,
            ir_mod,
            solver,
            strict,
            pw,
        ),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            check_model_lambda_domains(
                model_name,
                cond,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )?;
            check_model_lambda_domains(
                model_name,
                then_br,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )?;
            check_model_lambda_domains(
                model_name,
                else_br,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )
        }
        FormalExpr::Call { args, .. } | FormalExpr::ListLit(args) => {
            for a in args {
                check_model_lambda_domains(
                    model_name,
                    a,
                    ordered_vars,
                    var_tys,
                    all_models,
                    generics,
                    model_domains,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                )?;
            }
            Ok(())
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            check_model_lambda_domains(
                model_name,
                receiver,
                ordered_vars,
                var_tys,
                all_models,
                generics,
                model_domains,
                ir_mod,
                solver,
                strict,
                pw,
            )?;
            for a in args {
                check_model_lambda_domains(
                    model_name,
                    a,
                    ordered_vars,
                    var_tys,
                    all_models,
                    generics,
                    model_domains,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                )?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Checks via SMT that a non-lambda, call-free `#model` body provably stays within its
/// declared finite machine integer return type `[ret_lo, ret_hi]` under parameter range bounds.
#[allow(clippy::too_many_arguments)]
fn check_expr_return_range_under_vars(
    tag: &str,
    ordered_vars: &[(String, LogicTy)],
    body: &FormalExpr,
    ret_lo: &FormalInt,
    ret_hi: &FormalInt,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<(), String> {
    let pw = normalize_pointer_width(pw);
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut range_hyps: Vec<String> = Vec::new();
    for (pname, logic_ty) in ordered_vars {
        let sym = env.alloc_sym(logic_ty.smt_sort(), pname.clone());
        if let Some(guard) = logic_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        bound_params.insert(pname.clone(), (sym, logic_ty.clone()));
    }
    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut ctx = crate::expr::FormalEvalCtx {
        cur: &empty_env,
        entry: &empty_env,
        func: None,
        ir: ir_mod,
        extra: &empty_extra,
        contrib_deltas: None,
        declared: &mut env.declared,
        bound_vars: bound_params,
        qvar_counter: 0,
        allow_standalone_idents: false,
        allow_uninterpreted_calls: false,
    };
    let body_logic = ctx.lower_to_logic(body).map_err(|err| {
        format!(
            "failed lowering `#model` body for return-range check: {}",
            err.into_string()
        )
    })?;
    let body_smt = body_logic.emit_smt_for_width(pw);
    let concl = format!(
        "(and (<= {} {body_smt}) (<= {body_smt} {}))",
        ret_lo.to_smt_str(),
        ret_hi.to_smt_str()
    );
    let logic = if concl.contains("(forall ")
        || concl.contains("(exists ")
        || concl.contains("fp.")
        || range_hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("fp."))
    {
        "ALL"
    } else if concl.contains("seq.") || env.declared.values().any(|s| s.contains("Seq")) {
        "QF_SLIA"
    } else {
        "QF_LIA"
    };
    let vc = SmtVc {
        name: format!("{tag}::return_range"),
        logic: logic.to_owned(),
        declarations: env.declarations(),
        hypotheses: range_hyps,
        conclusion: concl,
        allow_vacuous: false,
    };
    let res = check_vc(&vc, solver, strict);
    if !res.is_proved(strict) {
        return Err(format!(
            "`#model` body can exceed declared return integer range [{ret_lo}, {ret_hi}]"
        ));
    }
    Ok(())
}

/// Validates a single `#model` declaration's parameter types, return type, body name binding,
/// strict type checking, return-type matching, declared return-type integer range, and
/// pre-simplification `D(body)` totality BEFORE ANY unfolding, `refl`, induction, rewriting,
/// or Lean 4 export!
#[allow(clippy::too_many_arguments)]
fn validate_single_model_body(
    md: &ModelFnDecl,
    self_ty: Option<&str>,
    all_models: &BTreeMap<String, &ModelFnDecl>,
    model_domains: &BTreeMap<String, (Vec<String>, LogicExpr)>,
    model_ret_intervals: &BTreeMap<String, IntInterval>,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<Option<(Vec<String>, LogicExpr)>, String> {
    let pw = normalize_pointer_width(pw);
    let mut ordered_vars: Vec<(String, LogicTy)> = Vec::with_capacity(md.params.len());
    let mut param_tys: BTreeMap<String, LogicTy> = BTreeMap::new();
    let mut param_intervals: BTreeMap<String, IntInterval> = BTreeMap::new();
    for (pname, pty) in &md.params {
        let lty = resolve_model_ty(pty, &md.generics, self_ty, ir_mod)
            .map_err(|err| format!("invalid parameter type `{pty}` on `{pname}`: {err}"))?;
        if let LogicTy::Int(w) = lty
            && w.is_machine()
            && let Some(bounds) = w.bounds(pw)
        {
            param_intervals.insert(pname.clone(), bounds);
        }
        ordered_vars.push((pname.clone(), lty.clone()));
        param_tys.insert(pname.clone(), lty);
    }

    let expected_ret = match md.return_ty.as_deref() {
        Some(rty) => Some((
            rty,
            resolve_model_ty(rty, &md.generics, self_ty, ir_mod)
                .map_err(|err| format!("invalid return type `{rty}`: {err}"))?,
        )),
        None => None,
    };

    let param_names: Vec<String> = md.params.iter().map(|(n, _)| n.clone()).collect();
    let default_param_dom = param_range_domain(&md.params, pw);

    let Some(body) = &md.body else {
        return Ok(if is_trivially_true(&default_param_dom) {
            None
        } else {
            Some((param_names, default_param_dom))
        });
    };

    // 1. Strict name-binding & expression type check (NO undeclared calls, NO field access on primitives!).
    let body_ty = infer_kernel_expr_ty(body, &param_tys, all_models, &md.generics, ir_mod)?;

    // 2. Declared return type MUST match inferred body type!
    if let Some((rty_str, exp_ty)) = &expected_ret {
        check_formal_arg_ty_compat(
            body,
            &body_ty,
            exp_ty,
            true,
            &param_tys,
            all_models,
            &md.generics,
            ir_mod,
        )
        .map_err(|detail| format!("return type mismatch for declared `{rty_str}`: {detail}"))?;
    }

    // 2b. Return-type integer range verification (P0-3): when `return_ty` is a finite machine
    //     integer (`u8`..`i64`, `usize`, `isize`), `body` MUST provably stay in `[lo(R), hi(R)]`
    //     for ALL inputs in parameter ranges!
    if let Some((rty_str, LogicTy::Int(ret_w))) = &expected_ret
        && ret_w.is_machine()
        && let Some((ret_lo, ret_hi)) = ret_w.bounds(pw)
    {
        let inferred = infer_expr_int_interval(body, &param_intervals, model_ret_intervals, pw);
        let interval_proved = matches!(
            &inferred,
            Some((lo, hi)) if lo >= &ret_lo && hi <= &ret_hi
        );
        if !interval_proved {
            let definitely_outside = matches!(
                &inferred,
                Some((lo, hi)) if lo > &ret_hi || hi < &ret_lo
            );
            if definitely_outside {
                let (lo, hi) = inferred.expect("checked Some");
                return Err(format!(
                    "model body value interval [{lo}, {hi}] is outside declared return type `{rty_str}` range [{ret_lo}, {ret_hi}]"
                ));
            }
            if !expr_has_lambda(body) && !expr_has_any_call(body) {
                check_expr_return_range_under_vars(
                    &md.name,
                    &ordered_vars,
                    body,
                    &ret_lo,
                    &ret_hi,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                )?;
            } else {
                return Err(format!(
                    "cannot prove `#model` body stays within declared return type `{rty_str}` range [{ret_lo}, {ret_hi}] (inferred interval: {inferred:?})"
                ));
            }
        }
    }

    // 3. Pre-simplification Domain of Definition `D(body)` MUST hold for ALL inputs in parameter domain,
    //    AND register BOTH parameter integer-range constraints AND `D(body)` in `model_domains`!
    if expr_has_lambda(body) {
        check_model_lambda_domains(
            &md.name,
            body,
            &ordered_vars,
            &param_tys,
            all_models,
            &md.generics,
            model_domains,
            ir_mod,
            solver,
            strict,
            pw,
        )?;
        Ok(if is_trivially_true(&default_param_dom) {
            None
        } else {
            Some((param_names, default_param_dom))
        })
    } else {
        match check_expr_pre_simp_domain_under_vars(
            &md.name,
            &ordered_vars,
            body,
            model_domains,
            ir_mod,
            solver,
            strict,
            pw,
        )? {
            Some((param_syms, d_body)) => {
                let sym_params: Vec<(String, String)> = param_syms
                    .iter()
                    .zip(md.params.iter())
                    .map(|(sym, (_, pty))| (sym.clone(), pty.clone()))
                    .collect();
                let pdom = param_range_domain(&sym_params, pw);
                let full_dom = conjoin_domain(pdom, d_body);
                Ok(if is_trivially_true(&full_dom) {
                    None
                } else {
                    Some((param_syms, full_dom))
                })
            }
            None => Ok(if is_trivially_true(&default_param_dom) {
                None
            } else {
                Some((param_names, default_param_dom))
            }),
        }
    }
}

/// Public F4 `#model` legality checker (body binding, typing, return-type matching,
/// declared return-type integer range, pre-simplification `D(body)` totality, AND recursive
/// well-foundedness) for callers (such as Lean 4 export and proof kernel) before any model
/// equation is registered, unfolded, or exported.
pub fn check_model_recursion_legality(
    spec: &SpecModule,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> (BTreeSet<String>, Vec<KernelViolation>) {
    let (illegal, _verified_rec, _model_domains, violations) =
        check_model_recursion_legality_full(spec, ir_mod, solver, strict, pw);
    (illegal, violations)
}

/// Standalone `#model` legality check over `spec.models` only (for direct Lean export
/// callers where `ir_mod` is unavailable and trait/impl `Self` models are not exported).
pub(crate) fn validate_standalone_models_for_lean(
    spec: &SpecModule,
    pw: u32,
) -> (BTreeSet<String>, Vec<KernelViolation>) {
    let standalone_spec = SpecModule {
        module_name: spec.module_name.clone(),
        models: spec.models.clone(),
        ..SpecModule::default()
    };
    check_model_recursion_legality(&standalone_spec, None, SmtSolver::Z3, false, pw)
}

/// Pre-checks strict recursive type well-formedness AND pre-simplification Domain of Definition
/// `D(statement)` (including `#model` parameter-range constraints via [`domain_env_for_models`])
/// BEFORE admitting or exporting a Lean 4 theorem. Rejects any statement with an ill-typed call
/// (e.g., `[i32; 2]` passed to `[i32; 3]` or `[bool; 2]`, `struct B` passed to `struct A`),
/// unproved model-argument range, or partial-op domain violation.
pub(crate) fn check_formal_statement_domain_for_lean(
    tag: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    exprs: &[FormalExpr],
    models: &[ModelFnDecl],
    ir: Option<&IrModule>,
    pw: u32,
) -> Result<(), String> {
    let pw = normalize_pointer_width(pw);
    let model_map: BTreeMap<String, &ModelFnDecl> =
        models.iter().map(|m| (m.name.clone(), m)).collect();

    // 0. Strict recursive type checking BEFORE any Lean theorem export!
    let mut var_tys: BTreeMap<String, LogicTy> = BTreeMap::new();
    for (p, ty) in params {
        let lt = resolve_formal_ty(ty, ir)
            .map_err(|err| format!("invalid parameter type `{ty}` on `{p}` in `{tag}`: {err}"))?;
        var_tys.insert(p.clone(), lt);
    }
    for r in requires {
        let rt = infer_kernel_expr_ty(r, &var_tys, &model_map, &[], ir)
            .map_err(|err| format!("type error in `requires` of `{tag}`: {err}"))?;
        if rt != LogicTy::Bool {
            return Err(format!(
                "`requires` of `{tag}` must be `bool`, found `{rt:?}`"
            ));
        }
    }
    for e in exprs {
        let et = infer_kernel_expr_ty(e, &var_tys, &model_map, &[], ir)
            .map_err(|err| format!("type error in statement of `{tag}`: {err}"))?;
        if et != LogicTy::Bool {
            return Err(format!(
                "statement of `{tag}` must be `bool`, found `{et:?}`"
            ));
        }
    }

    let param_intervals = param_intervals_from_list(params, pw);
    let model_ret_intervals = model_ret_intervals_from_map(&model_map, pw);
    let dom_env = domain_env_for_models(models, pw);
    let empty_recursive: BTreeSet<String> = BTreeSet::new();

    // Fast path: if no expression has unproved model-call ranges or partial ops, accept immediately!
    let mut needs_check = false;
    let mut req_call_doms: Vec<FormalExpr> = Vec::with_capacity(requires.len());
    for r in requires {
        let cd = extract_model_call_domain_formal(
            r,
            &model_map,
            &param_intervals,
            &model_ret_intervals,
            pw,
        );
        if cd != FormalExpr::Bool(true) || formal_has_partial_ops_only(r) {
            needs_check = true;
        }
        req_call_doms.push(cd);
    }
    let mut expr_call_doms: Vec<FormalExpr> = Vec::with_capacity(exprs.len());
    for e in exprs {
        let cd = extract_model_call_domain_formal(
            e,
            &model_map,
            &param_intervals,
            &model_ret_intervals,
            pw,
        );
        if cd != FormalExpr::Bool(true) || formal_has_partial_ops_only(e) {
            needs_check = true;
        }
        expr_call_doms.push(cd);
    }
    if !needs_check {
        return Ok(());
    }

    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut range_hyps: Vec<String> = Vec::new();
    let mut uses_seq = false;
    let mut uses_fp_or_bv = false;
    for (p, ty) in params {
        let logic_ty = resolve_formal_ty(ty, None).unwrap_or(LogicTy::Int(IntWidth::MathInt));
        if matches!(logic_ty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
            uses_seq = true;
        }
        if matches!(logic_ty, LogicTy::Float(_)) {
            uses_fp_or_bv = true;
        }
        let sym = env.alloc_sym(logic_ty.smt_sort(), p.clone());
        if let Some(guard) = logic_ty.range_guard_for_width(&sym, pw) {
            range_hyps.push(guard);
        }
        bound_params.insert(p.clone(), (sym, logic_ty));
    }

    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut qvar_counter = 0usize;
    let lower_expr = |e: &FormalExpr,
                      env: &mut crate::verify::SymEnv,
                      qvar_counter: &mut usize|
     -> Result<LogicExpr, String> {
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir: None,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: bound_params.clone(),
            qvar_counter: *qvar_counter,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: true,
        };
        let logic = ctx.lower_to_logic(e).map_err(|err| err.into_string())?;
        *qvar_counter = ctx.qvar_counter;
        Ok(logic)
    };

    let check_dom_vc = |vc_name: String,
                        hyps: &[String],
                        dom: &LogicExpr,
                        decls: Vec<String>,
                        declared_map: &BTreeMap<String, String>|
     -> Result<(), String> {
        if is_trivially_true(dom) {
            return Ok(());
        }
        let dom_smt = dom.emit_smt_for_width(pw);
        let logic = if dom_smt.contains("(forall ")
            || dom_smt.contains("(exists ")
            || dom_smt.contains("fp.")
            || uses_fp_or_bv
            || hyps
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("fp."))
        {
            "ALL"
        } else if dom_smt.contains("seq.")
            || uses_seq
            || hyps.iter().any(|h| h.contains("seq."))
            || declared_map.values().any(|s| s.contains("Seq"))
        {
            "QF_SLIA"
        } else {
            "QF_LIA"
        };
        let vc = SmtVc {
            name: vc_name,
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps.to_vec(),
            conclusion: dom_smt,
            allow_vacuous: false,
        };
        let res = check_vc(&vc, SmtSolver::Z3, false);
        if !res.is_proved(false) {
            return Err(format!(
                "pre-simplification domain of definition `D(statement)` failed for `{tag}` (out-of-range `#model` argument or undefined operation)"
            ));
        }
        Ok(())
    };

    let mut cur_hyps = range_hyps;
    for (idx, (req, cd)) in requires.iter().zip(req_call_doms.iter()).enumerate() {
        let mut dom = LogicExpr::Bool(true);
        if *cd != FormalExpr::Bool(true) {
            let unfolded_cd = unfold_smt_models(cd, &model_map, &empty_recursive);
            dom = conjoin_domain(dom, lower_expr(&unfolded_cd, &mut env, &mut qvar_counter)?);
        }
        if formal_has_partial_ops_only(req) {
            let unfolded_req = unfold_smt_models(req, &model_map, &empty_recursive);
            let req_logic = lower_expr(&unfolded_req, &mut env, &mut qvar_counter)?;
            dom = conjoin_domain(dom, domain_of_definition(&req_logic, &dom_env));
        }
        check_dom_vc(
            format!("{tag}::lean_pre_req_{idx}::domain"),
            &cur_hyps,
            &dom,
            env.declarations(),
            &env.declared,
        )?;
        let unfolded_req = unfold_smt_models(req, &model_map, &empty_recursive);
        if let Ok(req_logic) = lower_expr(&unfolded_req, &mut env, &mut qvar_counter) {
            cur_hyps.push(req_logic.emit_smt_for_width(pw));
        }
    }

    for (idx, (e, cd)) in exprs.iter().zip(expr_call_doms.iter()).enumerate() {
        let mut dom = LogicExpr::Bool(true);
        if *cd != FormalExpr::Bool(true) {
            let unfolded_cd = unfold_smt_models(cd, &model_map, &empty_recursive);
            dom = conjoin_domain(dom, lower_expr(&unfolded_cd, &mut env, &mut qvar_counter)?);
        }
        if formal_has_partial_ops_only(e) {
            let unfolded_e = unfold_smt_models(e, &model_map, &empty_recursive);
            let e_logic = lower_expr(&unfolded_e, &mut env, &mut qvar_counter)?;
            dom = conjoin_domain(dom, domain_of_definition(&e_logic, &dom_env));
        }
        check_dom_vc(
            format!("{tag}::lean_pre_ens_{idx}::domain"),
            &cur_hyps,
            &dom,
            env.declarations(),
            &env.declared,
        )?;
    }

    Ok(())
}

/// Validates a non-boolean or boolean formal expression (such as a `#spec`-local `let` /
/// `ghost let` initializer) for strict name binding, recursive type safety, and
/// pre-simplification Domain of Definition `D(expr)` (including `#model` parameter ranges
/// and div/mod-by-zero guards) under parameter ranges and prior `requires` clauses.
pub(crate) fn check_formal_expr_for_lean(
    tag: &str,
    var_tys: &BTreeMap<String, LogicTy>,
    requires: &[FormalExpr],
    expr: &FormalExpr,
    models: &[ModelFnDecl],
    ir: Option<&IrModule>,
    pw: u32,
) -> Result<(), String> {
    let pw = normalize_pointer_width(pw);
    let model_map: BTreeMap<String, &ModelFnDecl> =
        models.iter().map(|m| (m.name.clone(), m)).collect();

    // 1. Strict name binding & recursive type checking (rejects `missing`, `1 + true`, etc.).
    let _ty = infer_kernel_expr_ty(expr, var_tys, &model_map, &[], ir)
        .map_err(|err| format!("type/binding error in `{tag}`: {err}"))?;

    // 2. Pre-simplification Domain of Definition `D(expr)` (rejects `1 / 0`, out-of-range model args, etc.).
    let mut param_intervals: BTreeMap<String, IntInterval> = BTreeMap::new();
    for (vname, vty) in var_tys {
        if let LogicTy::Int(w) = vty
            && w.is_machine()
            && let Some(bounds) = w.bounds(pw)
        {
            param_intervals.insert(vname.clone(), bounds);
        }
    }
    let model_ret_intervals = model_ret_intervals_from_map(&model_map, pw);
    let cd = extract_model_call_domain_formal(
        expr,
        &model_map,
        &param_intervals,
        &model_ret_intervals,
        pw,
    );
    let has_partial = formal_has_partial_ops_only(expr);
    if cd == FormalExpr::Bool(true) && !has_partial {
        return Ok(());
    }

    let dom_env = domain_env_for_models(models, pw);
    let empty_recursive: BTreeSet<String> = BTreeSet::new();
    let mut env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let mut bound_params: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
    let mut cur_hyps: Vec<String> = Vec::new();
    let mut uses_seq = false;
    let mut uses_fp_or_bv = false;
    for (vname, vty) in var_tys {
        if matches!(vty, LogicTy::Seq(_) | LogicTy::Array { .. }) {
            uses_seq = true;
        }
        if matches!(vty, LogicTy::Float(_)) {
            uses_fp_or_bv = true;
        }
        let sym = env.alloc_sym(vty.smt_sort(), vname.clone());
        if let Some(guard) = vty.range_guard_for_width(&sym, pw) {
            cur_hyps.push(guard);
        }
        bound_params.insert(vname.clone(), (sym, vty.clone()));
    }

    let empty_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut qvar_counter = 0usize;
    let lower_expr = |e: &FormalExpr,
                      env: &mut crate::verify::SymEnv,
                      qvar_counter: &mut usize|
     -> Result<LogicExpr, String> {
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_env,
            entry: &empty_env,
            func: None,
            ir,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut env.declared,
            bound_vars: bound_params.clone(),
            qvar_counter: *qvar_counter,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: true,
        };
        let logic = ctx.lower_to_logic(e).map_err(|err| err.into_string())?;
        *qvar_counter = ctx.qvar_counter;
        Ok(logic)
    };

    for req in requires {
        let unfolded_req = unfold_smt_models(req, &model_map, &empty_recursive);
        if let Ok(req_logic) = lower_expr(&unfolded_req, &mut env, &mut qvar_counter) {
            cur_hyps.push(req_logic.emit_smt_for_width(pw));
        }
    }

    let mut dom = LogicExpr::Bool(true);
    if cd != FormalExpr::Bool(true) {
        let unfolded_cd = unfold_smt_models(&cd, &model_map, &empty_recursive);
        dom = conjoin_domain(dom, lower_expr(&unfolded_cd, &mut env, &mut qvar_counter)?);
    }
    if has_partial {
        let unfolded_e = unfold_smt_models(expr, &model_map, &empty_recursive);
        let e_logic = lower_expr(&unfolded_e, &mut env, &mut qvar_counter)?;
        dom = conjoin_domain(dom, domain_of_definition(&e_logic, &dom_env));
    }
    if is_trivially_true(&dom) {
        return Ok(());
    }

    let dom_smt = dom.emit_smt_for_width(pw);
    let logic = if dom_smt.contains("(forall ")
        || dom_smt.contains("(exists ")
        || dom_smt.contains("fp.")
        || uses_fp_or_bv
        || cur_hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("fp."))
    {
        "ALL"
    } else if dom_smt.contains("seq.")
        || uses_seq
        || cur_hyps.iter().any(|h| h.contains("seq."))
        || env.declared.values().any(|s| s.contains("Seq"))
    {
        "QF_SLIA"
    } else {
        "QF_LIA"
    };
    let vc = SmtVc {
        name: format!("{tag}::lean_let_domain"),
        logic: logic.to_owned(),
        declarations: env.declarations(),
        hypotheses: cur_hyps,
        conclusion: dom_smt,
        allow_vacuous: false,
    };
    let res = check_vc(&vc, SmtSolver::Z3, false);
    if !res.is_proved(false) {
        return Err(format!(
            "pre-simplification domain of definition `D(let)` failed for `{tag}` (undefined operation such as div/mod by zero or out-of-range `#model` argument)"
        ));
    }
    Ok(())
}

type ModelLegalityOutput = (
    BTreeSet<String>,
    BTreeSet<String>,
    BTreeMap<String, (Vec<String>, LogicExpr)>,
    Vec<KernelViolation>,
);

fn check_model_recursion_legality_full(
    spec: &SpecModule,
    ir_mod: Option<&IrModule>,
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> ModelLegalityOutput {
    let pw = normalize_pointer_width(pw);
    let mut all_models: BTreeMap<String, &ModelFnDecl> = BTreeMap::new();
    let mut model_self_tys: BTreeMap<String, String> = BTreeMap::new();
    let mut model_nodes: Vec<String> = Vec::new();

    for m in &spec.models {
        if all_models.insert(m.name.clone(), m).is_none() {
            model_nodes.push(m.name.clone());
        }
    }
    for tc in &spec.trait_contracts {
        for m in &tc.models {
            if all_models.insert(m.name.clone(), m).is_none() {
                model_nodes.push(m.name.clone());
            }
            model_self_tys
                .entry(m.name.clone())
                .or_insert_with(|| "Self".to_owned());
        }
    }
    for ib in &spec.impl_bindings {
        for m in &ib.models {
            if all_models.insert(m.name.clone(), m).is_none() {
                model_nodes.push(m.name.clone());
            }
            model_self_tys.insert(m.name.clone(), ib.target_type.clone());
        }
    }

    let known_models: BTreeSet<String> = all_models.keys().cloned().collect();
    let mut call_graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, md) in &all_models {
        let mut deps = BTreeSet::new();
        if let Some(body) = &md.body {
            collect_expr_call_deps(body, &known_models, &mut deps);
        }
        call_graph.insert(name.clone(), deps);
    }

    // Process SCCs in Tarjan reverse topological order (callees before callers).
    let sccs = tarjan_sccs(&model_nodes, &call_graph);
    let mut illegal_models: BTreeSet<String> = BTreeSet::new();
    let mut verified_recursive_models: BTreeSet<String> = BTreeSet::new();
    let mut model_domains: BTreeMap<String, (Vec<String>, LogicExpr)> = BTreeMap::new();
    let mut safe_models: BTreeMap<String, &ModelFnDecl> = BTreeMap::new();
    let mut verified_ret_intervals: BTreeMap<String, IntInterval> = BTreeMap::new();
    let mut violations: Vec<KernelViolation> = Vec::new();

    for scc in sccs {
        // Pre-seed parameter range domains and return-type intervals for current SCC members
        // (by well-founded induction, recursive self/mutual calls in a valid decreasing SCC
        // must respect parameter ranges and may assume callees return within their declared `R`).
        let mut scc_ret_intervals = verified_ret_intervals.clone();
        for name in &scc {
            if let Some(md) = all_models.get(name) {
                let pdom = param_range_domain(&md.params, pw);
                if !is_trivially_true(&pdom) {
                    let pnames = md.params.iter().map(|(n, _)| n.clone()).collect();
                    model_domains.insert(name.clone(), (pnames, pdom));
                }
                if let Some(rty) = md.return_ty.as_deref()
                    && let Some(w) = int_width_from_type_name(rty)
                    && let Some(bounds) = w.bounds(pw)
                {
                    scc_ret_intervals.insert(name.clone(), bounds);
                }
            }
        }

        // Step A: Validate body name-binding, strict typing, return-type matching,
        // return-type integer range, and pre-simplification `D(body)` on EVERY member
        // of the SCC BEFORE unfolding or recursion!
        let mut scc_body_failed = false;
        for name in &scc {
            let calls_illegal = call_graph
                .get(name)
                .is_some_and(|ds| ds.iter().any(|d| illegal_models.contains(d)));
            if calls_illegal {
                illegal_models.insert(name.clone());
                violations.push(KernelViolation::K2IllegalModelBody {
                    model: name.clone(),
                    reason: format!("`#model {name}` calls an illegal or undefined `#model`"),
                });
                scc_body_failed = true;
                continue;
            }
            if let Some(md) = all_models.get(name) {
                let self_ty = model_self_tys.get(name).map(String::as_str);
                match validate_single_model_body(
                    md,
                    self_ty,
                    &all_models,
                    &model_domains,
                    &scc_ret_intervals,
                    ir_mod,
                    solver,
                    strict,
                    pw,
                ) {
                    Ok(Some(dom_entry)) => {
                        model_domains.insert(name.clone(), dom_entry);
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        illegal_models.insert(name.clone());
                        violations.push(KernelViolation::K2IllegalModelBody {
                            model: name.clone(),
                            reason,
                        });
                        scc_body_failed = true;
                    }
                }
            }
        }

        if scc_body_failed {
            // If any member of a cyclic SCC failed body validation, reject ALL members of the SCC.
            if is_cyclic_scc(&scc, &call_graph) {
                for m in &scc {
                    illegal_models.insert(m.clone());
                    model_domains.remove(m);
                }
            } else {
                for m in &scc {
                    if illegal_models.contains(m) {
                        model_domains.remove(m);
                    }
                }
            }
            continue;
        }

        if !is_cyclic_scc(&scc, &call_graph) {
            let name = &scc[0];
            if let Some(md) = all_models.get(name) {
                safe_models.insert(name.clone(), md);
                if let Some(bounds) = scc_ret_intervals.get(name).cloned() {
                    verified_ret_intervals.insert(name.clone(), bounds);
                }
            }
            continue;
        }

        // Step B: Cyclic SCC well-foundedness + call-site domain legality check.
        match verify_model_scc_well_founded(
            &scc,
            &all_models,
            &safe_models,
            &verified_recursive_models,
            &model_domains,
            ir_mod,
            solver,
            strict,
            pw,
        ) {
            Ok(()) => {
                for m in &scc {
                    verified_recursive_models.insert(m.clone());
                    if let Some(md) = all_models.get(m) {
                        safe_models.insert(m.clone(), md);
                    }
                    if let Some(bounds) = scc_ret_intervals.get(m).cloned() {
                        verified_ret_intervals.insert(m.clone(), bounds);
                    }
                }
            }
            Err(reason) => {
                for m in &scc {
                    illegal_models.insert(m.clone());
                    model_domains.remove(m);
                }
                violations.push(KernelViolation::K2IllegalRecursiveModel {
                    models: scc,
                    reason,
                });
            }
        }
    }

    (
        illegal_models,
        verified_recursive_models,
        model_domains,
        violations,
    )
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

    #[test]
    fn p1_2_inapplicable_proof_method_is_incomplete_and_p0_4_model_obligations() {
        use crate::ledger::{ProofPolicy, ProveVerdict};

        // 1. Boss P1-2: `#lemma eq(x: u8) { ensures x <= 255 #proof { refl } }` is TRUE;
        //    `refl` simply cannot close it -> MUST be Incomplete (NEVER Refuted!).
        let (v_inc, l_inc) = run_kernel("#lemma eq(x: u8) { ensures x <= 255 #proof { refl } }\n");
        assert_eq!(v_inc.len(), 1);
        assert!(matches!(
            v_inc[0],
            KernelViolation::K8ProofStepFailed { .. }
        ));
        assert_eq!(v_inc[0].failure_kind(), FailureKind::ProofCheckRejected);
        assert_eq!(
            l_inc.verdict_for_policy(ProofPolicy::StrictHybrid),
            ProveVerdict::Incomplete,
            "inapplicable refl on true `x <= 255` MUST be Incomplete (NEVER Refuted): {:?}",
            l_inc.failures
        );

        // 2. Ground falsehood `#lemma bad() { ensures 1 == 2 #proof { refl } }` -> Refuted!
        let (v_ref, l_ref) = run_kernel("#lemma bad() { ensures 1 == 2 #proof { refl } }\n");
        assert_eq!(v_ref.len(), 1);
        assert!(matches!(
            v_ref[0],
            KernelViolation::K8PropertyRefuted { .. }
        ));
        assert_eq!(
            l_ref.verdict_for_policy(ProofPolicy::StrictHybrid),
            ProveVerdict::Refuted,
            "ground false `1 == 2` must be Refuted: {:?}",
            l_ref.failures
        );

        // 3. P0-4: valid `#model` emits `model::<name>` as ProvedKernel + kernel_checked_lemmas;
        //    illegal `#model` emits `model::<name>` as Failed + SpecError.
        let (v_m_ok, l_m_ok) = run_kernel("#model fn id_u8(x: u8) -> u8 { x }\n");
        assert!(v_m_ok.is_empty(), "valid model violations: {v_m_ok:?}");
        assert!(
            l_m_ok.obligations.iter().any(|o| {
                o.name == "model::id_u8" && o.status == ObligationStatus::ProvedKernel
            }),
            "expected ProvedKernel `model::id_u8`: {:?}",
            l_m_ok.obligations
        );
        assert!(
            l_m_ok.kernel_checked_lemmas.iter().any(|r| {
                r.obligation == "model::id_u8" && r.engine == "zil-kernel-model-legality"
            }),
            "expected ProofRecord for `model::id_u8`: {:?}",
            l_m_ok.kernel_checked_lemmas
        );

        let (v_m_bad, l_m_bad) = run_kernel("#model fn bad_u8(x: u8) -> u8 { 256 }\n");
        assert!(!v_m_bad.is_empty());
        assert!(
            l_m_bad
                .obligations
                .iter()
                .any(|o| o.name == "model::bad_u8" && o.status == ObligationStatus::Failed),
            "expected Failed `model::bad_u8`: {:?}",
            l_m_bad.obligations
        );
        assert_eq!(
            l_m_bad.verdict_for_policy(ProofPolicy::StrictHybrid),
            ProveVerdict::SpecError
        );
    }
}
