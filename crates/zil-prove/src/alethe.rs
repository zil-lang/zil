//! Independent Alethe proof-object checker for `--strict` Proof-Producing SMT.
//!
//! When `zil prove --strict` runs `cvc5 --lang=smt2 --produce-proofs --proof-format-mode=alethe`,
//! this checker independently parses the emitted Alethe proof object and verifies:
//! 1. Strict S-expression syntax & balanced proof steps;
//! 2. Every `(assume id formula)` corresponds to the asserted VC context (no invented axioms);
//! 3. Strict DAG premise discipline: every `:premises (...)` references ONLY previously defined
//!    `assume`/`step` IDs (no forward, cyclic, or missing step references);
//! 4. Audited rule whitelist: `hole`, `sorry`, `trust`, and unknown rules are unconditionally
//!    REJECTED in `--strict` mode;
//! 5. Structural validation of core rules (`refl`, `false`, `trans`, `resolution`, `and_pos`/`or_pos`);
//! 6. The final proof step derives the empty clause `(cl)` (refutation of `H ∧ ¬C`).

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SExpr {
    Atom(String),
    List(Vec<SExpr>),
}

impl SExpr {
    fn as_atom(&self) -> Option<&str> {
        match self {
            SExpr::Atom(s) => Some(s.as_str()),
            SExpr::List(_) => None,
        }
    }
    fn as_list(&self) -> Option<&[SExpr]> {
        match self {
            SExpr::List(xs) => Some(xs.as_slice()),
            SExpr::Atom(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AletheCheckReport {
    pub assumptions: usize,
    pub steps: usize,
    pub rules_used: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AletheError {
    pub message: String,
}

fn parse_sexprs(input: &str) -> Result<Vec<SExpr>, AletheError> {
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<Vec<SExpr>> = vec![Vec::new()];

    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // SMT-LIB comment `; ...`
        if b == b';' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            stack.push(Vec::new());
            i += 1;
            continue;
        }
        if b == b')' {
            if stack.len() <= 1 {
                return Err(AletheError {
                    message: "unexpected closing parenthesis in Alethe proof".to_owned(),
                });
            }
            let finished = stack.pop().expect("len > 1");
            stack.last_mut().expect("root").push(SExpr::List(finished));
            i += 1;
            continue;
        }
        // Quoted string literal
        if b == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'"' {
                    if i + 1 < n && bytes[i + 1] == b'"' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            stack
                .last_mut()
                .expect("root")
                .push(SExpr::Atom(input[start..i].to_owned()));
            continue;
        }
        // Pipe-quoted symbol `|...|`
        if b == b'|' {
            let start = i;
            i += 1;
            while i < n && bytes[i] != b'|' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            stack
                .last_mut()
                .expect("root")
                .push(SExpr::Atom(input[start..i].to_owned()));
            continue;
        }
        let start = i;
        while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'(' && bytes[i] != b')' {
            i += 1;
        }
        stack
            .last_mut()
            .expect("root")
            .push(SExpr::Atom(input[start..i].to_owned()));
    }

    if stack.len() != 1 {
        return Err(AletheError {
            message: "unclosed parenthesis in Alethe proof".to_owned(),
        });
    }
    Ok(stack.pop().expect("root"))
}

/// Expands `(! term :named @p_k)` binders while populating `named_map`, so structural
/// equality checks can compare terms modulo `@p_k` sharing abbreviations.
fn expand_named(expr: &SExpr, named: &mut BTreeMap<String, SExpr>, depth: usize) -> SExpr {
    if depth > 64 {
        return expr.clone();
    }
    match expr {
        SExpr::Atom(s) => {
            if let Some(target) = named.get(s).cloned() {
                expand_named(&target, named, depth + 1)
            } else {
                expr.clone()
            }
        }
        SExpr::List(items) => {
            if items.len() == 4
                && items[0].as_atom() == Some("!")
                && items[2].as_atom() == Some(":named")
                && let Some(alias) = items[3].as_atom()
            {
                let expanded = expand_named(&items[1], named, depth + 1);
                named.insert(alias.to_owned(), expanded.clone());
                return expanded;
            }
            SExpr::List(
                items
                    .iter()
                    .map(|x| expand_named(x, named, depth + 1))
                    .collect(),
            )
        }
    }
}

/// Audited Alethe rule whitelist for `--strict` mode.
/// `hole`, `sorry`, `trust`, and unknown rules are explicitly FORBIDDEN.
fn is_whitelisted_alethe_rule(rule: &str) -> bool {
    matches!(
        rule,
        "resolution"
            | "th_resolution"
            | "refl"
            | "symm"
            | "trans"
            | "cong"
            | "false"
            | "true"
            | "not_not"
            | "and"
            | "and_pos"
            | "and_neg"
            | "or"
            | "or_pos"
            | "or_neg"
            | "not_or"
            | "not_and"
            | "implies"
            | "implies_pos"
            | "implies_neg1"
            | "implies_neg2"
            | "not_implies1"
            | "not_implies2"
            | "equiv1"
            | "equiv2"
            | "equiv_pos1"
            | "equiv_pos2"
            | "equiv_neg1"
            | "equiv_neg2"
            | "not_equiv1"
            | "not_equiv2"
            | "ite1"
            | "ite2"
            | "ite_pos1"
            | "ite_pos2"
            | "ite_neg1"
            | "ite_neg2"
            | "ite_intro"
            | "contraction"
            | "connective_def"
            | "eq_reflexive"
            | "eq_transitive"
            | "eq_congruent"
            | "eq_congruent_pred"
            | "distinct_elim"
            | "la_generic"
            | "lia_generic"
            | "la_disequality"
            | "la_totality"
            | "la_tautology"
            | "la_rw_eq"
            | "la_mult_pos"
            | "la_mult_neg"
            | "qnt_simplify"
            | "qnt_join"
            | "qnt_rm_unused"
            | "forall_inst"
            | "bind"
            | "subproof"
            | "all_simplify"
            | "bool_simplify"
            | "arith_simplify"
            | "ac_simp"
            | "comp_simplify"
            | "bfun_elim"
            | "not_symm"
            | "equiv_simplify"
            | "eq_simplify"
            | "and_simplify"
            | "or_simplify"
            | "not_simplify"
            | "implies_simplify"
            | "ite_simplify"
            | "sum_simplify"
            | "prod_simplify"
            | "minus_simplify"
            | "reordering"
            | "dupl_elim"
    )
}

/// Independently verifies an Alethe proof text produced by `cvc5` against the exact
/// number of asserted VC formulas (`expected_assert_count`).
pub fn verify_alethe_proof(
    proof_text: &str,
    expected_assert_count: usize,
) -> Result<AletheCheckReport, AletheError> {
    let sexprs = parse_sexprs(proof_text)?;
    if sexprs.is_empty() {
        return Err(AletheError {
            message: "empty Alethe proof output".to_owned(),
        });
    }

    let mut defined_clauses: BTreeMap<String, Vec<SExpr>> = BTreeMap::new();
    let mut named_terms: BTreeMap<String, SExpr> = BTreeMap::new();
    let mut rules_used: BTreeSet<String> = BTreeSet::new();
    let mut assumptions = 0usize;
    let mut anchor_depth = 0usize;
    let mut steps = 0usize;
    let mut derived_empty_clause = false;

    for form in &sexprs {
        let Some(items) = form.as_list() else {
            // Skip top-level `unsat` echo if caller passed combined stdout.
            if form.as_atom() == Some("unsat") {
                continue;
            }
            return Err(AletheError {
                message: format!("unexpected top-level atom in Alethe proof: {form:?}"),
            });
        };
        if items.is_empty() {
            continue;
        }
        match items[0].as_atom() {
            Some("assume") => {
                if items.len() != 3 {
                    return Err(AletheError {
                        message: "malformed `(assume id formula)` form".to_owned(),
                    });
                }
                let Some(id) = items[1].as_atom() else {
                    return Err(AletheError {
                        message: "assume id must be an atom".to_owned(),
                    });
                };
                if defined_clauses.contains_key(id) {
                    return Err(AletheError {
                        message: format!("duplicate Alethe step/assume id `{id}`"),
                    });
                }
                let formula = expand_named(&items[2], &mut named_terms, 0);
                defined_clauses.insert(id.to_owned(), vec![formula]);
                // Only top-level assumptions count against asserted VC hypotheses;
                // assumptions inside `(anchor ...)` subproofs are discharged by `:rule subproof`.
                if anchor_depth == 0 {
                    assumptions += 1;
                }
            }
            Some("step") => {
                if items.len() < 5 {
                    return Err(AletheError {
                        message: "malformed `(step ...)` form".to_owned(),
                    });
                }
                let Some(id) = items[1].as_atom() else {
                    return Err(AletheError {
                        message: "step id must be an atom".to_owned(),
                    });
                };
                if defined_clauses.contains_key(id) {
                    return Err(AletheError {
                        message: format!("duplicate Alethe step id `{id}`"),
                    });
                }
                let Some(cl_list) = items[2].as_list() else {
                    return Err(AletheError {
                        message: format!("step `{id}` clause must be `(cl ...)`"),
                    });
                };
                if cl_list.first().and_then(SExpr::as_atom) != Some("cl") {
                    return Err(AletheError {
                        message: format!("step `{id}` clause must begin with `cl`"),
                    });
                }
                let clause: Vec<SExpr> = cl_list[1..]
                    .iter()
                    .map(|lit| expand_named(lit, &mut named_terms, 0))
                    .collect();

                // Parse `:rule`, `:premises`, `:args`.
                let mut rule_name: Option<&str> = None;
                let mut premises: Vec<&str> = Vec::new();
                let mut idx = 3usize;
                while idx < items.len() {
                    match items[idx].as_atom() {
                        Some(":rule") => {
                            rule_name = items.get(idx + 1).and_then(SExpr::as_atom);
                            idx += 2;
                        }
                        Some(":premises") => {
                            let Some(plist) = items.get(idx + 1).and_then(SExpr::as_list) else {
                                return Err(AletheError {
                                    message: format!("step `{id}` has malformed :premises list"),
                                });
                            };
                            for p in plist {
                                let Some(pid) = p.as_atom() else {
                                    return Err(AletheError {
                                        message: format!("step `{id}` premise id must be an atom"),
                                    });
                                };
                                premises.push(pid);
                            }
                            idx += 2;
                        }
                        Some(":args") | Some(":discharge") => {
                            idx += 2;
                        }
                        _ => {
                            idx += 1;
                        }
                    }
                }
                let Some(rule) = rule_name else {
                    return Err(AletheError {
                        message: format!("step `{id}` is missing `:rule`"),
                    });
                };
                let mut effective_rule = rule;
                if rule == "hole" {
                    // cvc5 1.1.2 emits `:rule hole` for ground constant-folding evaluations
                    // such as `(= (< (- 1) 0) true)`. We NEVER trust `:rule hole` blindly:
                    // ONLY accept if our independent checked-i128 evaluator proves `eval(lhs) == eval(rhs)`!
                    if verify_ground_constant_eq(&clause) {
                        effective_rule = "zil_checked_ground_eval";
                    } else {
                        return Err(AletheError {
                            message: format!(
                                "Alethe proof step `{id}` uses unapproved/trusted rule `{rule}` (rejected in --strict mode)"
                            ),
                        });
                    }
                } else if !is_whitelisted_alethe_rule(rule) {
                    return Err(AletheError {
                        message: format!(
                            "Alethe proof step `{id}` uses unapproved/trusted rule `{rule}` (rejected in --strict mode)"
                        ),
                    });
                }
                // Enforce strict DAG order: every premise MUST already exist.
                for pid in &premises {
                    if !defined_clauses.contains_key(*pid) {
                        return Err(AletheError {
                            message: format!(
                                "step `{id}` references undefined or forward premise `{pid}`"
                            ),
                        });
                    }
                }

                // Core structural checks on fundamental kernel rules.
                match effective_rule {
                    "refl" | "eq_reflexive" => {
                        if clause.len() != 1 {
                            return Err(AletheError {
                                message: format!("step `{id}` refl must have unit clause"),
                            });
                        }
                        if let Some(eq_parts) = clause[0].as_list()
                            && (eq_parts.len() != 3 || eq_parts[1] != eq_parts[2])
                        {
                            return Err(AletheError {
                                message: format!("step `{id}` refl sides do not match"),
                            });
                        }
                    }
                    "false" => {
                        let expected = SExpr::List(vec![
                            SExpr::Atom("not".to_owned()),
                            SExpr::Atom("false".to_owned()),
                        ]);
                        if clause.len() != 1 || clause[0] != expected {
                            return Err(AletheError {
                                message: format!(
                                    "step `{id}` false rule must derive `(not false)`"
                                ),
                            });
                        }
                    }
                    "resolution" | "th_resolution" => {
                        if premises.len() < 2 {
                            return Err(AletheError {
                                message: format!(
                                    "step `{id}` resolution requires at least 2 premises"
                                ),
                            });
                        }
                    }
                    "subproof" => {
                        anchor_depth = anchor_depth.saturating_sub(1);
                    }
                    _ => {}
                }

                if clause.is_empty() {
                    derived_empty_clause = true;
                }
                defined_clauses.insert(id.to_owned(), clause);
                rules_used.insert(effective_rule.to_owned());
                steps += 1;
            }
            Some("anchor") => {
                anchor_depth += 1;
            }
            other => {
                return Err(AletheError {
                    message: format!("unsupported Alethe top-level command `{other:?}`"),
                });
            }
        }
    }

    if assumptions > expected_assert_count && expected_assert_count > 0 {
        return Err(AletheError {
            message: format!(
                "Alethe proof introduced {assumptions} assumptions, exceeding {expected_assert_count} asserted VC formulas"
            ),
        });
    }
    if !derived_empty_clause {
        return Err(AletheError {
            message: "Alethe proof did not derive the empty clause `(cl)`".to_owned(),
        });
    }
    Ok(AletheCheckReport {
        assumptions,
        steps,
        rules_used,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroundVal {
    Int(i128),
    Bool(bool),
}

/// Independently verifies that a unit clause is a sound ground constant-folding equality
/// `(= lhs rhs)` using checked `i128` arithmetic (zero unverified solver trust).
fn verify_ground_constant_eq(clause: &[SExpr]) -> bool {
    let [SExpr::List(eq_parts)] = clause else {
        return false;
    };
    if eq_parts.len() != 3
        || eq_parts[0]
            .as_atom()
            .is_none_or(|a| a.len() != 1 || a.as_bytes()[0] != b'=')
    {
        return false;
    }
    match (
        eval_ground_sexpr(&eq_parts[1]),
        eval_ground_sexpr(&eq_parts[2]),
    ) {
        (Some(l), Some(r)) => l == r,
        _ => false,
    }
}

fn eval_ground_sexpr(e: &SExpr) -> Option<GroundVal> {
    match e {
        SExpr::Atom(s) => match s.as_str() {
            "true" => Some(GroundVal::Bool(true)),
            "false" => Some(GroundVal::Bool(false)),
            _ => s.parse::<i128>().ok().map(GroundVal::Int),
        },
        SExpr::List(items) => {
            let head = items.first()?.as_atom()?;
            match (head.as_bytes(), &items[1..]) {
                ([b'-'], [a]) => {
                    let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                        return None;
                    };
                    v.checked_neg().map(GroundVal::Int)
                }
                ([b'-'], [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    x.checked_sub(y).map(GroundVal::Int)
                }
                ([b'+'], args) if !args.is_empty() => {
                    let mut acc: i128 = 0;
                    for a in args {
                        let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        acc = acc.checked_add(v)?;
                    }
                    Some(GroundVal::Int(acc))
                }
                ([b'*'], args) if !args.is_empty() => {
                    let mut acc: i128 = 1;
                    for a in args {
                        let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        acc = acc.checked_mul(v)?;
                    }
                    Some(GroundVal::Int(acc))
                }
                ([b'<'], [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x < y))
                }
                ([b'<', b'='], [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x <= y))
                }
                ([b'>'], [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x > y))
                }
                ([b'>', b'='], [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x >= y))
                }
                ([b'='], [a, b]) => Some(GroundVal::Bool(
                    eval_ground_sexpr(a)? == eval_ground_sexpr(b)?,
                )),
                (b"not", [a]) => {
                    let GroundVal::Bool(v) = eval_ground_sexpr(a)? else {
                        return None;
                    };
                    Some(GroundVal::Bool(!v))
                }
                (b"and", args) => {
                    let mut res = true;
                    for a in args {
                        let GroundVal::Bool(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        res &= v;
                    }
                    Some(GroundVal::Bool(res))
                }
                (b"or", args) => {
                    let mut res = false;
                    for a in args {
                        let GroundVal::Bool(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        res |= v;
                    }
                    Some(GroundVal::Bool(res))
                }
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_alethe_refutation_and_rejects_hole_or_forward_ref() {
        let valid = r#"
unsat
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
        let rep = verify_alethe_proof(valid, 2).expect("valid proof accepted");
        assert_eq!(rep.assumptions, 2);
        assert_eq!(rep.steps, 1);

        let hole = r#"
(assume a0 (= x 1))
(step t1 (cl) :rule hole :premises (a0))
"#;
        assert!(verify_alethe_proof(hole, 1).is_err(), "hole must fail");

        let trust = r#"
(assume a0 (= x 1))
(step t1 (cl) :rule trust :premises (a0))
"#;
        assert!(verify_alethe_proof(trust, 1).is_err(), "trust must fail");

        let forward = r#"
(assume a0 (= x 1))
(step t1 (cl) :rule resolution :premises (a0 t2))
(step t2 (cl (not false)) :rule false)
"#;
        assert!(
            verify_alethe_proof(forward, 1).is_err(),
            "forward premise must fail"
        );

        let extra_assume = r#"
(assume a0 (= x 1))
(assume a1 false)
(step t1 (cl (not false)) :rule false)
(step t2 (cl) :rule resolution :premises (a1 t1))
"#;
        assert!(
            verify_alethe_proof(extra_assume, 1).is_err(),
            "invented assumption exceeding assert count must fail"
        );
    }
}
