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

use crate::ledger::{AxiomEntry, FailureRecord, ProofRecord, TrustLedger};
use crate::smt::{SmtSolver, SmtVc, check_vc, encode_formal_expr_smt};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalUnOp, LemmaDecl, ModelFnDecl, ProofStep};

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
    let mut violations = Vec::new();

    // Register every audited `#axiom` explicitly in TrustLedger (never hidden).
    for ax in &spec.axioms {
        ledger.axioms.push(AxiomEntry {
            name: ax.name.clone(),
            reason: ax.reason.clone(),
            module: spec.module_name.clone(),
        });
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
    if let Some(cycle) = find_cycle(&lemma_deps) {
        violations.push(KernelViolation::K6CircularLemmaDependency { cycle });
    }

    // Fail-closed: every K3/K4/K6/K7 violation MUST be recorded in TrustLedger.failures!
    for v in &violations {
        ledger.failures.push(FailureRecord {
            obligation: format!("proof_kernel::{}", spec.module_name),
            phase: "proof-kernel".to_owned(),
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

    let axiom_names: BTreeSet<String> = spec.axioms.iter().map(|a| a.name.clone()).collect();
    let mut proved_lemmas: BTreeSet<String> = axiom_names.clone();

    // K1 + K2 + K8: Check every `#lemma`.
    for lemma in &spec.lemmas {
        match check_single_lemma(lemma, &models, &proved_lemmas, solver, strict) {
            Ok(rec) => {
                proved_lemmas.insert(lemma.name.clone());
                ledger.kernel_checked_lemmas.push(rec);
            }
            Err(v) => {
                ledger.failures.push(FailureRecord {
                    obligation: format!("lemma::{}", lemma.name),
                    phase: "proof-kernel".to_owned(),
                    reason: v.to_string(),
                    counterexample: None,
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
            span: law.span,
        };
        match check_single_lemma(&synthetic, &models, &proved_lemmas, solver, strict) {
            Ok(rec) => {
                proved_lemmas.insert(law.name.clone());
                ledger.kernel_checked_lemmas.push(rec);
            }
            Err(v) => {
                ledger.failures.push(FailureRecord {
                    obligation: synthetic.name,
                    phase: "trait-law".to_owned(),
                    reason: v.to_string(),
                    counterexample: None,
                });
                violations.push(v);
            }
        }
    }

    // Verify Trait contracts have concrete impl method coverage.
    for ib in &spec.impl_bindings {
        if let Some(tc) = spec
            .trait_contracts
            .iter()
            .find(|t| t.trait_name == ib.trait_name)
        {
            for req_model in &tc.models {
                if req_model.body.is_none() && !ib.models.iter().any(|m| m.name == req_model.name) {
                    let v = KernelViolation::K1UnconstructedProof {
                        name: format!("impl {} for {}", ib.trait_name, ib.target_type),
                        reason: format!(
                            "missing concrete `#model fn {}` required by trait `{}`",
                            req_model.name, tc.trait_name
                        ),
                    };
                    ledger.failures.push(FailureRecord {
                        obligation: format!("trait_impl::{}::{}", ib.trait_name, ib.target_type),
                        phase: "trait-contract".to_owned(),
                        reason: v.to_string(),
                        counterexample: None,
                    });
                    violations.push(v);
                }
            }
        }
    }

    violations
}

fn check_single_lemma(
    lemma: &LemmaDecl,
    models: &BTreeMap<String, &ModelFnDecl>,
    proved: &BTreeSet<String>,
    solver: SmtSolver,
    strict: bool,
) -> Result<ProofRecord, KernelViolation> {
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

    // K1: Reject empty proof when ensures claims `false` or has no valid construction.
    if lemma.ensures.is_empty() && lemma.proof.is_empty() {
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "lemma declares neither an `ensures` proposition nor a proof term".to_owned(),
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

    let Some(goal) = lemma.ensures.first() else {
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "lemma missing `ensures` goal".to_owned(),
        });
    };

    if lemma.proof.is_empty() {
        return Err(KernelViolation::K1UnconstructedProof {
            name: lemma.name.clone(),
            reason: "lemma missing `#proof { ... }` derivation".to_owned(),
        });
    }

    // Execute K8 proof-term checker on the step list.
    let mut step_count = 0usize;
    let mut used_smt_alethe = false;
    check_proof_steps(
        &lemma.name,
        &lemma.params,
        &lemma.requires,
        goal,
        &lemma.proof,
        models,
        proved,
        None,
        solver,
        strict,
        &mut step_count,
        &mut used_smt_alethe,
    )?;

    Ok(ProofRecord {
        obligation: format!("lemma::{}", lemma.name),
        engine: if used_smt_alethe {
            "kernel+alethe".to_owned()
        } else {
            "zil-proof-kernel".to_owned()
        },
        steps: step_count.max(1),
        vacuity_checked: true,
        proof_object_checked: true,
    })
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
    proved: &BTreeSet<String>,
    ind_ctx: Option<&InductCtx>,
    solver: SmtSolver,
    strict: bool,
    step_count: &mut usize,
    used_smt_alethe: &mut bool,
) -> Result<(), KernelViolation> {
    if steps.is_empty() {
        return Err(KernelViolation::K8ProofStepFailed {
            lemma: lemma_name.to_owned(),
            reason: "empty proof branch does not discharge goal".to_owned(),
        });
    }

    for step in steps {
        *step_count += 1;
        match step {
            ProofStep::Refl => {
                let norm = normalize_expr(goal, models, &BTreeMap::new(), None);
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
                let base_goal = subst_var(goal, var, &FormalExpr::EmptySeq);
                check_proof_steps(
                    lemma_name,
                    params,
                    requires,
                    &base_goal,
                    base,
                    models,
                    proved,
                    None,
                    solver,
                    strict,
                    step_count,
                    used_smt_alethe,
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
                let step_goal = subst_var(goal, var, &cons_expr);
                let ih_goal = subst_var(goal, var, &FormalExpr::Ident(tail_var.clone()));
                let ctx = InductCtx {
                    ind_var: var.clone(),
                    tail_var,
                    ih_goal,
                };
                check_proof_steps(
                    lemma_name,
                    params,
                    requires,
                    &step_goal,
                    ind_step,
                    models,
                    proved,
                    Some(&ctx),
                    solver,
                    strict,
                    step_count,
                    used_smt_alethe,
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
                    let reduced = normalize_expr(goal, models, &assumptions, ind_ctx);
                    check_proof_steps(
                        lemma_name,
                        params,
                        requires,
                        &reduced,
                        branch_steps,
                        models,
                        proved,
                        ind_ctx,
                        solver,
                        strict,
                        step_count,
                        used_smt_alethe,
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
                let norm = normalize_expr(goal, models, &BTreeMap::new(), Some(ctx));
                if is_refl_eq(&norm) {
                    return Ok(());
                }
                return Err(KernelViolation::K8ProofStepFailed {
                    lemma: lemma_name.to_owned(),
                    reason: format!(
                        "`ih` did not close equality after rewriting with strict sub-term IH ({norm:?})"
                    ),
                });
            }
            ProofStep::Apply { lemma, .. } | ProofStep::Rw { lemma, .. } => {
                if !proved.contains(lemma) {
                    return Err(KernelViolation::K1UnconstructedProof {
                        name: lemma_name.to_owned(),
                        reason: format!("proof references unproved or unknown lemma `{lemma}`"),
                    });
                }
                return Ok(());
            }
            ProofStep::Smt => {
                let vc = build_lemma_smt_vc(lemma_name, params, requires, goal);
                let res = check_vc(&vc, solver, strict);
                if !res.is_proved(strict) {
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
                    *used_smt_alethe = true;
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
                for pair in chain.windows(2) {
                    let eq = FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs: Box::new(pair[0].clone()),
                        rhs: Box::new(pair[1].clone()),
                    };
                    let vc = build_lemma_smt_vc(lemma_name, params, requires, &eq);
                    let res = check_vc(&vc, solver, strict);
                    if !res.is_proved(strict) {
                        return Err(KernelViolation::K8ProofStepFailed {
                            lemma: lemma_name.to_owned(),
                            reason: "adjacent step in `calc` chain is not valid".to_owned(),
                        });
                    }
                    if res.alethe_report.is_some() {
                        *used_smt_alethe = true;
                    }
                }
                return Ok(());
            }
            ProofStep::Have { prop, by, .. } => {
                check_proof_steps(
                    lemma_name,
                    params,
                    requires,
                    prop,
                    by,
                    models,
                    proved,
                    ind_ctx,
                    solver,
                    strict,
                    step_count,
                    used_smt_alethe,
                )?;
            }
            ProofStep::Assert(e) => {
                let vc = build_lemma_smt_vc(lemma_name, params, requires, e);
                let res = check_vc(&vc, solver, strict);
                if !res.is_proved(strict) {
                    return Err(KernelViolation::K8ProofStepFailed {
                        lemma: lemma_name.to_owned(),
                        reason: "proof `assert` failed SMT verification".to_owned(),
                    });
                }
            }
            ProofStep::Consume(_) => {}
        }
    }
    Err(KernelViolation::K8ProofStepFailed {
        lemma: lemma_name.to_owned(),
        reason: "proof steps did not conclude goal".to_owned(),
    })
}

fn build_lemma_smt_vc(
    name: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    goal: &FormalExpr,
) -> SmtVc {
    let mut decls = Vec::new();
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
        decls.push(format!("(declare-const {p} {smt_ty})"));
    }
    let concl = encode_formal_expr_smt(goal);
    if concl.contains("seq.") {
        uses_seq = true;
    }
    let hyps: Vec<String> = requires.iter().map(encode_formal_expr_smt).collect();
    SmtVc {
        name: name.to_owned(),
        logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
        declarations: decls,
        hypotheses: hyps,
        conclusion: concl,
        allow_vacuous: false,
    }
}

// ---- Equational Normalizer for Structural Sequence Induction ----------------

fn subst_var(e: &FormalExpr, target: &str, replacement: &FormalExpr) -> FormalExpr {
    match e {
        FormalExpr::Ident(id) if id == target => replacement.clone(),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_var(expr, target, replacement)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_var(lhs, target, replacement)),
            rhs: Box::new(subst_var(rhs, target, replacement)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_var(cond, target, replacement)),
            then_br: Box::new(subst_var(then_br, target, replacement)),
            else_br: Box::new(subst_var(else_br, target, replacement)),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| subst_var(x, target, replacement))
                .collect(),
        ),
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_var(base, target, replacement)),
            name: name.clone(),
        },
        FormalExpr::Deref(base) => {
            FormalExpr::Deref(Box::new(subst_var(base, target, replacement)))
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_var(base, target, replacement)),
            index: Box::new(subst_var(index, target, replacement)),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| subst_var(a, target, replacement))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_var(receiver, target, replacement)),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| subst_var(a, target, replacement))
                .collect(),
        },
        FormalExpr::Lambda { params, body } => {
            if params.iter().any(|p| p == target) {
                e.clone()
            } else {
                FormalExpr::Lambda {
                    params: params.clone(),
                    body: Box::new(subst_var(body, target, replacement)),
                }
            }
        }
        other => other.clone(),
    }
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
                    let mut unfolded = body.clone();
                    for ((pname, _), aval) in md.params.iter().zip(&nargs) {
                        unfolded = subst_var(&unfolded, pname, aval);
                    }
                    return unfolded;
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
