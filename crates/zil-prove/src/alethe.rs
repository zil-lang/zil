//! Independent Semantic Alethe Proof-Object Checker for `--strict` Proof-Producing SMT.
//!
//! When `zil prove --strict` runs `cvc5 --lang=smt2 --produce-proofs --proof-format-mode=alethe`,
//! this checker independently parses and **semantically verifies** every step of the emitted
//! Alethe proof object:
//! 1. Strict S-expression syntax & balanced proof steps;
//! 2. **Exact Assumption Content Verification**: every top-level `(assume id formula)` MUST
//!    structurally match an actual asserted VC formula (`vc.hypotheses` or `(not vc.conclusion)`)
//!    — never merely counting assumptions;
//! 3. Strict lexical/DAG scoping: every `:premises (...)` references ONLY previously defined
//!    visible IDs, and subproof-local IDs are popped when `(step ... :rule subproof)` exits;
//! 4. **Zero Blind Whitelisting**: EVERY accepted rule is semantically verified (clause
//!    resolution computes actual complementary literal elimination, rejecting invalid steps
//!    such as `x = 1, x >= 0 => (cl)`; `refl`/`symm`/`not_symm`/`trans`/`cong` verify exact
//!    equalities; boolean rules verify exact patterns; `la_generic` verifies checked rational
//!    Farkas sums; simplification rules verify exact algebraic normal-form equality; `:rule hole`
//!    is accepted ONLY if checked `i128` ground evaluation proves `eval(lhs) == eval(rhs)`);
//! 5. Any unsupported, trusted, or `sorry`/`trust` rule is unconditionally REJECTED;
//! 6. The proof MUST derive the empty clause `(cl)` at top-level (`anchor_stack.is_empty()`).

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmtOp {
    Eq,
    Add,
    Sub,
    Mul,
    Div,
    IntDiv,
    IntMod,
    Lt,
    Le,
    Gt,
    Ge,
    Implies,
    Not,
    And,
    Or,
    Ite,
    SeqConcat,
    SeqUnit,
    SeqLen,
    SeqPrefixOf,
    SeqExtract,
    SeqContains,
}

fn is_b1(bytes: &[u8], b0: u8) -> bool {
    bytes.len() == 1 && bytes[0] == b0
}

fn is_b2(bytes: &[u8], b0: u8, b1: u8) -> bool {
    bytes.len() == 2 && bytes[0] == b0 && bytes[1] == b1
}

fn parse_smt_op(head: &str) -> Option<SmtOp> {
    let b = head.as_bytes();
    if is_b1(b, b'=') {
        Some(SmtOp::Eq)
    } else if is_b1(b, b'+') {
        Some(SmtOp::Add)
    } else if is_b1(b, b'-') {
        Some(SmtOp::Sub)
    } else if is_b1(b, b'*') {
        Some(SmtOp::Mul)
    } else if is_b1(b, b'/') {
        Some(SmtOp::Div)
    } else if is_b1(b, b'<') {
        Some(SmtOp::Lt)
    } else if is_b2(b, b'<', b'=') {
        Some(SmtOp::Le)
    } else if is_b1(b, b'>') {
        Some(SmtOp::Gt)
    } else if is_b2(b, b'>', b'=') {
        Some(SmtOp::Ge)
    } else if is_b2(b, b'=', b'>') {
        Some(SmtOp::Implies)
    } else {
        match head {
            "div" => Some(SmtOp::IntDiv),
            "mod" => Some(SmtOp::IntMod),
            "not" => Some(SmtOp::Not),
            "and" => Some(SmtOp::And),
            "or" => Some(SmtOp::Or),
            "ite" => Some(SmtOp::Ite),
            "seq.++" | "str.++" => Some(SmtOp::SeqConcat),
            "seq.unit" => Some(SmtOp::SeqUnit),
            "seq.len" | "str.len" => Some(SmtOp::SeqLen),
            "seq.prefixof" | "str.prefixof" => Some(SmtOp::SeqPrefixOf),
            "seq.extract" | "str.substr" => Some(SmtOp::SeqExtract),
            "seq.contains" | "str.contains" => Some(SmtOp::SeqContains),
            _ => None,
        }
    }
}

fn sexpr_head_op(e: &SExpr) -> Option<(SmtOp, &[SExpr])> {
    let items = e.as_list()?;
    let op = parse_smt_op(items.first()?.as_atom()?)?;
    Some((op, &items[1..]))
}

fn as_not(e: &SExpr) -> Option<&SExpr> {
    match sexpr_head_op(e) {
        Some((SmtOp::Not, [inner])) => Some(inner),
        _ => None,
    }
}

fn as_eq(e: &SExpr) -> Option<(&SExpr, &SExpr)> {
    match sexpr_head_op(e) {
        Some((SmtOp::Eq, [a, b])) => Some((a, b)),
        _ => None,
    }
}

fn mk_not(e: SExpr) -> SExpr {
    SExpr::List(vec![SExpr::Atom("not".to_owned()), e])
}

fn is_complement(a: &SExpr, b: &SExpr) -> bool {
    as_not(a) == Some(b) || as_not(b) == Some(a)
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

/// Parsed SMT-LIB2 sort classification for Alethe sort-consistency checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortKind {
    Int,
    Real,
    Bool,
    Seq,
    Float,
    Other,
}

/// Sort environment extracted from VC SMT-LIB2 declarations and logic.
#[derive(Clone, Debug)]
struct AletheSortEnv {
    symbols: BTreeMap<String, SortKind>,
    /// When `true`, integer tightening (`P < 0 <=> P + 1 <= 0`, `not (P >= 0) <=> -P - 1 >= 0`)
    /// is ONLY permitted when EVERY variable/atom in the polynomial is provably `SortKind::Int`.
    require_declared_int_sorts: bool,
    /// Explicitly forbids integer tightening when the VC logic is pure real arithmetic.
    real_only_logic: bool,
}

impl AletheSortEnv {
    fn legacy_untyped() -> Self {
        Self {
            symbols: BTreeMap::new(),
            require_declared_int_sorts: false,
            real_only_logic: false,
        }
    }

    fn from_declarations(declarations: &[String], logic: &str) -> Result<Self, AletheError> {
        let mut symbols = BTreeMap::new();
        for decl in declarations {
            let trimmed = decl.trim();
            if trimmed.is_empty() {
                continue;
            }
            let forms = parse_sexprs(trimmed)?;
            for form in forms {
                let Some(items) = form.as_list() else {
                    continue;
                };
                match items.first().and_then(SExpr::as_atom) {
                    Some("declare-const") if items.len() == 3 => {
                        if let Some(name) = items[1].as_atom() {
                            symbols.insert(name.to_owned(), parse_sort_sexpr(&items[2]));
                        }
                    }
                    Some("declare-fun") if items.len() == 4 => {
                        if let Some(name) = items[1].as_atom() {
                            symbols.insert(name.to_owned(), parse_sort_sexpr(&items[3]));
                        }
                    }
                    Some("define-fun") if items.len() >= 5 => {
                        if let Some(name) = items[1].as_atom() {
                            symbols.insert(name.to_owned(), parse_sort_sexpr(&items[3]));
                        }
                    }
                    _ => {}
                }
            }
        }
        let upper = logic.trim().to_ascii_uppercase();
        let real_only_logic = matches!(
            upper.as_str(),
            "QF_LRA" | "LRA" | "QF_NRA" | "NRA" | "QF_RDL" | "RDL" | "QF_UFLRA" | "UFLRA"
        );
        Ok(Self {
            symbols,
            require_declared_int_sorts: true,
            real_only_logic,
        })
    }

    fn term_is_int(&self, e: &SExpr) -> bool {
        if self.real_only_logic {
            return false;
        }
        if parse_int_const(e).is_some() {
            return true;
        }
        match e {
            SExpr::Atom(name) => {
                // Decimal literals (e.g. `0.5`) are Real, never Int.
                if name.contains('.') && name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    return false;
                }
                if let Some(&sort) = self.symbols.get(name) {
                    sort == SortKind::Int
                } else {
                    !self.require_declared_int_sorts
                }
            }
            SExpr::List(items) => {
                let Some(head) = items.first().and_then(SExpr::as_atom) else {
                    return false;
                };
                if let Some(op) = parse_smt_op(head) {
                    match op {
                        SmtOp::SeqLen => true,
                        SmtOp::IntDiv | SmtOp::IntMod => true,
                        SmtOp::Div => false, // Real division `/` yields Real
                        SmtOp::Add | SmtOp::Sub | SmtOp::Mul => {
                            items[1..].iter().all(|arg| self.term_is_int(arg))
                        }
                        SmtOp::Ite if items.len() == 4 => {
                            self.term_is_int(&items[2]) && self.term_is_int(&items[3])
                        }
                        _ => false,
                    }
                } else if head == "to_int" || head == "bv2nat" {
                    true
                } else if head == "to_real" || head == "fp.to_real" {
                    false
                } else if let Some(&sort) = self.symbols.get(head) {
                    sort == SortKind::Int
                } else {
                    !self.require_declared_int_sorts
                }
            }
        }
    }

    fn poly_all_int(&self, poly: &LinPoly) -> bool {
        if self.real_only_logic || !poly.is_integer() {
            return false;
        }
        poly.coeffs.keys().all(|term| self.term_is_int(term))
    }
}

fn parse_sort_sexpr(s: &SExpr) -> SortKind {
    match s {
        SExpr::Atom(a) => match a.as_str() {
            "Int" => SortKind::Int,
            "Real" => SortKind::Real,
            "Bool" => SortKind::Bool,
            _ => SortKind::Other,
        },
        SExpr::List(items) => match items.first().and_then(SExpr::as_atom) {
            Some("Seq") => SortKind::Seq,
            Some("_") if items.get(1).and_then(SExpr::as_atom) == Some("FloatingPoint") => {
                SortKind::Float
            }
            _ => SortKind::Other,
        },
    }
}

/// Expands `(! term :named @p_k)` sharing binders and canonicalizes `str.*` <-> `seq.*`
/// aliases emitted by cvc5's sequence theory printer.
fn expand_named(
    expr: &SExpr,
    named: &mut BTreeMap<String, SExpr>,
    depth: usize,
) -> Result<SExpr, AletheError> {
    if depth > 96 {
        return Err(AletheError {
            message: "Alethe named-term expansion exceeded recursion depth limit".to_owned(),
        });
    }
    match expr {
        SExpr::Atom(s) => {
            if let Some(target) = named.get(s).cloned() {
                expand_named(&target, named, depth + 1)
            } else {
                Ok(SExpr::Atom(canon_smt_atom(s).to_owned()))
            }
        }
        SExpr::List(items) => {
            if items.len() == 4
                && items[0].as_atom() == Some("!")
                && items[2].as_atom() == Some(":named")
                && let Some(alias) = items[3].as_atom()
            {
                let expanded = expand_named(&items[1], named, depth + 1)?;
                if let Some(existing) = named.get(alias)
                    && existing != &expanded
                {
                    return Err(AletheError {
                        message: format!(
                            "conflicting redefinition of Alethe `:named` alias `{alias}`"
                        ),
                    });
                }
                named.insert(alias.to_owned(), expanded.clone());
                return Ok(expanded);
            }
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                out.push(expand_named(x, named, depth + 1)?);
            }
            Ok(SExpr::List(out))
        }
    }
}

fn canon_smt_atom(s: &str) -> &str {
    match s {
        "str.++" => "seq.++",
        "str.len" => "seq.len",
        "str.prefixof" => "seq.prefixof",
        "str.substr" => "seq.extract",
        "str.contains" => "seq.contains",
        _ => s,
    }
}

fn parse_expected_asserts(expected_asserts: &[String]) -> Result<BTreeSet<SExpr>, AletheError> {
    let mut set = BTreeSet::new();
    let mut dummy_named = BTreeMap::new();
    for raw in expected_asserts {
        let mut parsed = parse_sexprs(raw)?;
        if parsed.len() != 1 {
            return Err(AletheError {
                message: format!("expected single S-expr assertion, got `{raw}`"),
            });
        }
        let expanded = expand_named(&parsed.pop().expect("len 1"), &mut dummy_named, 0)?;
        set.insert(expanded);
    }
    Ok(set)
}

#[derive(Clone, Debug)]
struct AnchorFrame {
    step_id: String,
    assumptions: Vec<(String, SExpr)>,
    local_ids: Vec<String>,
    last_clause: Option<Vec<SExpr>>,
    last_depends_on_goal: bool,
    saved_named_terms: BTreeMap<String, SExpr>,
}

/// Independently and **semantically** verifies an Alethe proof text produced by `cvc5`
/// against the exact set of asserted VC formulas (`expected_asserts`, containing each
/// hypothesis formula and `(not <conclusion>)`).
pub fn verify_alethe_proof(
    proof_text: &str,
    expected_asserts: &[String],
) -> Result<AletheCheckReport, AletheError> {
    verify_alethe_proof_internal(
        proof_text,
        expected_asserts,
        &AletheSortEnv::legacy_untyped(),
        None,
        true,
    )
}

/// Hardened independent Alethe proof-object verifier enforcing:
/// - declaration & logic sort consistency (never applying integer tightening to `Real` symbols),
/// - exact negated-conclusion dependency when `allow_vacuous == false`,
/// - scoped `:named` aliases across `anchor`/`subproof` boundaries,
/// - full semantic verification of every proof rule.
pub fn verify_alethe_proof_checked(
    proof_text: &str,
    expected_asserts: &[String],
    declarations: &[String],
    logic: &str,
    negated_goal: Option<&str>,
    allow_vacuous: bool,
) -> Result<AletheCheckReport, AletheError> {
    let sort_env = AletheSortEnv::from_declarations(declarations, logic)?;
    let neg_goal_sexpr = match negated_goal {
        Some(raw) => {
            let mut parsed = parse_sexprs(raw)?;
            if parsed.len() != 1 {
                return Err(AletheError {
                    message: format!("expected single S-expr negated goal, got `{raw}`"),
                });
            }
            let mut dummy_named = BTreeMap::new();
            Some(expand_named(
                &parsed.pop().expect("len 1"),
                &mut dummy_named,
                0,
            )?)
        }
        None => None,
    };
    verify_alethe_proof_internal(
        proof_text,
        expected_asserts,
        &sort_env,
        neg_goal_sexpr.as_ref(),
        allow_vacuous,
    )
}

fn verify_alethe_proof_internal(
    proof_text: &str,
    expected_asserts: &[String],
    sort_env: &AletheSortEnv,
    negated_goal: Option<&SExpr>,
    allow_vacuous: bool,
) -> Result<AletheCheckReport, AletheError> {
    let sexprs = parse_sexprs(proof_text)?;
    if sexprs.is_empty() {
        return Err(AletheError {
            message: "empty Alethe proof output".to_owned(),
        });
    }
    let allowed_assumptions = parse_expected_asserts(expected_asserts)?;

    let mut defined_clauses: BTreeMap<String, Vec<SExpr>> = BTreeMap::new();
    let mut depends_on_goal: BTreeMap<String, bool> = BTreeMap::new();
    let mut named_terms: BTreeMap<String, SExpr> = BTreeMap::new();
    let mut rules_used: BTreeSet<String> = BTreeSet::new();
    let mut anchor_stack: Vec<AnchorFrame> = Vec::new();
    let mut top_assumptions = 0usize;
    let mut steps = 0usize;
    let mut derived_empty_clause = false;
    let mut empty_clause_used_goal = false;

    for form in &sexprs {
        let Some(items) = form.as_list() else {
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
                let formula = expand_named(&items[2], &mut named_terms, 0)?;
                let is_goal_assume = if let Some(frame) = anchor_stack.last_mut() {
                    frame.assumptions.push((id.to_owned(), formula.clone()));
                    frame.local_ids.push(id.to_owned());
                    false
                } else {
                    // Exact assumption content verification against asserted VC formulas!
                    if !allowed_assumptions.contains(&formula) {
                        return Err(AletheError {
                            message: format!(
                                "top-level Alethe `(assume {id} ...)` formula does not match any asserted VC formula"
                            ),
                        });
                    }
                    top_assumptions += 1;
                    negated_goal.is_some_and(|ng| ng == &formula)
                };
                defined_clauses.insert(id.to_owned(), vec![formula]);
                depends_on_goal.insert(id.to_owned(), is_goal_assume);
            }
            Some("anchor") => {
                let mut target_step = None;
                let mut idx = 1usize;
                while idx < items.len() {
                    if items[idx].as_atom() == Some(":step") {
                        target_step = items.get(idx + 1).and_then(SExpr::as_atom);
                        idx += 2;
                    } else if items[idx].as_atom() == Some(":args") {
                        // Quantifier binding anchors (`bind`) are not yet semantically verified.
                        return Err(AletheError {
                            message: "parameterized `:args` anchor (quantifier bind) is not semantically verified in --strict mode".to_owned(),
                        });
                    } else {
                        idx += 1;
                    }
                }
                let Some(step_id) = target_step else {
                    return Err(AletheError {
                        message: "malformed `(anchor :step <id>)` form".to_owned(),
                    });
                };
                anchor_stack.push(AnchorFrame {
                    step_id: step_id.to_owned(),
                    assumptions: Vec::new(),
                    local_ids: Vec::new(),
                    last_clause: None,
                    last_depends_on_goal: false,
                    saved_named_terms: named_terms.clone(),
                });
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

                // First scan step metadata so `:rule subproof` restores outer `:named` scope
                // BEFORE expanding the closing subproof step's own clause & `:args`.
                let mut rule_name: Option<&str> = None;
                let mut premises: Vec<&str> = Vec::new();
                let mut raw_rule_args: Vec<&SExpr> = Vec::new();
                let mut discharge_ids: Vec<&str> = Vec::new();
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
                        Some(":args") => {
                            let Some(alist) = items.get(idx + 1).and_then(SExpr::as_list) else {
                                return Err(AletheError {
                                    message: format!("step `{id}` has malformed :args list"),
                                });
                            };
                            for a in alist {
                                raw_rule_args.push(a);
                            }
                            idx += 2;
                        }
                        Some(":discharge") => {
                            let Some(dlist) = items.get(idx + 1).and_then(SExpr::as_list) else {
                                return Err(AletheError {
                                    message: format!("step `{id}` has malformed :discharge list"),
                                });
                            };
                            for d in dlist {
                                let Some(did) = d.as_atom() else {
                                    return Err(AletheError {
                                        message: format!(
                                            "step `{id}` discharge id must be an atom"
                                        ),
                                    });
                                };
                                discharge_ids.push(did);
                            }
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

                // For `:rule subproof`, pop the anchor frame and restore outer `:named` scope
                // so inner `:named` aliases never leak into or overwrite outer scope!
                let popped_frame = if rule == "subproof" {
                    let Some(frame) = anchor_stack.pop() else {
                        return Err(AletheError {
                            message: format!("step `{id}` :rule subproof without matching anchor"),
                        });
                    };
                    if frame.step_id != id {
                        return Err(AletheError {
                            message: format!(
                                "subproof step `{id}` does not match anchor `:step {}`",
                                frame.step_id
                            ),
                        });
                    }
                    named_terms = frame.saved_named_terms.clone();
                    Some(frame)
                } else {
                    None
                };

                let mut clause: Vec<SExpr> = Vec::with_capacity(cl_list.len().saturating_sub(1));
                for lit in &cl_list[1..] {
                    clause.push(expand_named(lit, &mut named_terms, 0)?);
                }
                let mut rule_args: Vec<SExpr> = Vec::with_capacity(raw_rule_args.len());
                for a in raw_rule_args {
                    rule_args.push(expand_named(a, &mut named_terms, 0)?);
                }

                // Enforce strict DAG order: every premise MUST already be defined & in scope.
                let mut prem_clauses: Vec<&[SExpr]> = Vec::with_capacity(premises.len());
                let mut step_depends_on_goal = false;
                for pid in &premises {
                    let Some(pc) = defined_clauses.get(*pid) else {
                        return Err(AletheError {
                            message: format!(
                                "step `{id}` references undefined, out-of-scope, or forward premise `{pid}`"
                            ),
                        });
                    };
                    if depends_on_goal.get(*pid).copied().unwrap_or(false) {
                        step_depends_on_goal = true;
                    }
                    prem_clauses.push(pc.as_slice());
                }

                // Semantic verification of EVERY accepted rule (ZERO blind rules!).
                let effective_rule = if let Some(frame) = popped_frame {
                    verify_subproof_step(id, &frame, &discharge_ids, &clause)?;
                    step_depends_on_goal |= frame.last_depends_on_goal;
                    // Pop subproof-local IDs so outer steps cannot reference discharged assumptions!
                    for lid in &frame.local_ids {
                        defined_clauses.remove(lid);
                        depends_on_goal.remove(lid);
                    }
                    "subproof"
                } else {
                    verify_rule_semantically(
                        id,
                        rule,
                        &prem_clauses,
                        &rule_args,
                        &clause,
                        sort_env,
                    )?
                };

                if let Some(frame) = anchor_stack.last_mut() {
                    frame.local_ids.push(id.to_owned());
                    frame.last_clause = Some(clause.clone());
                    frame.last_depends_on_goal = step_depends_on_goal;
                } else if clause.is_empty() {
                    derived_empty_clause = true;
                    if step_depends_on_goal {
                        empty_clause_used_goal = true;
                    }
                }

                defined_clauses.insert(id.to_owned(), clause);
                depends_on_goal.insert(id.to_owned(), step_depends_on_goal);
                rules_used.insert(effective_rule.to_owned());
                steps += 1;
            }
            other => {
                return Err(AletheError {
                    message: format!("unsupported Alethe top-level command `{other:?}`"),
                });
            }
        }
    }

    if !anchor_stack.is_empty() {
        return Err(AletheError {
            message: "unclosed `(anchor ...)` subproof in Alethe proof".to_owned(),
        });
    }
    if !derived_empty_clause {
        return Err(AletheError {
            message: "Alethe proof did not derive the empty clause `(cl)` at top level".to_owned(),
        });
    }
    if !allow_vacuous && negated_goal.is_some() && !empty_clause_used_goal {
        return Err(AletheError {
            message: "Alethe proof derived `(cl)` without depending on the negated conclusion assertion (vacuous proof rejected)".to_owned(),
        });
    }
    Ok(AletheCheckReport {
        assumptions: top_assumptions,
        steps,
        rules_used,
    })
}

fn verify_subproof_step(
    id: &str,
    frame: &AnchorFrame,
    discharge_ids: &[&str],
    clause: &[SExpr],
) -> Result<(), AletheError> {
    let Some(last_cl) = &frame.last_clause else {
        return Err(AletheError {
            message: format!("subproof `{id}` contains no derivation steps"),
        });
    };
    if discharge_ids.len() != frame.assumptions.len() {
        return Err(AletheError {
            message: format!(
                "subproof `{id}` discharge count ({}) does not match anchor assumptions ({})",
                discharge_ids.len(),
                frame.assumptions.len()
            ),
        });
    }
    let mut expected_lits: Vec<SExpr> = Vec::with_capacity(frame.assumptions.len() + last_cl.len());
    for (did, (aid, aform)) in discharge_ids.iter().zip(&frame.assumptions) {
        if *did != aid.as_str() {
            return Err(AletheError {
                message: format!(
                    "subproof `{id}` discharged `{did}`, expected anchor assumption `{aid}`"
                ),
            });
        }
        expected_lits.push(mk_not(aform.clone()));
    }
    expected_lits.extend(last_cl.iter().cloned());

    // Every expected literal (negated assumption or subproof conclusion literal) must appear in `clause`.
    for lit in &expected_lits {
        if !clause.contains(lit) {
            return Err(AletheError {
                message: format!(
                    "subproof `{id}` conclusion is missing expected literal from discharged assumptions or final step"
                ),
            });
        }
    }
    Ok(())
}

fn verify_rule_semantically<'a>(
    id: &str,
    rule: &'a str,
    premises: &[&[SExpr]],
    rule_args: &[SExpr],
    clause: &[SExpr],
    sort_env: &AletheSortEnv,
) -> Result<&'a str, AletheError> {
    match rule {
        "resolution" | "th_resolution" => {
            verify_resolution(id, premises, clause)?;
            Ok(rule)
        }
        "refl" | "eq_reflexive" => {
            if clause.len() == 1
                && let Some((l, r)) = as_eq(&clause[0])
                && l == r
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `{rule}` must be unit equality `(= t t)`"),
                })
            }
        }
        "symm" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some((a, b)) = as_eq(&premises[0][0])
                && let Some((c, d)) = as_eq(&clause[0])
                && a == d
                && b == c
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `symm` failed equality symmetry check"),
                })
            }
        }
        "not_symm" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some(p_in) = as_not(&premises[0][0])
                && let Some(c_in) = as_not(&clause[0])
                && let Some((a, b)) = as_eq(p_in)
                && let Some((c, d)) = as_eq(c_in)
                && a == d
                && b == c
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_symm` failed disequality symmetry check"),
                })
            }
        }
        "trans" => {
            if premises.len() < 2 || clause.len() != 1 {
                return Err(AletheError {
                    message: format!("step `{id}` `trans` requires >= 2 unit equality premises"),
                });
            }
            let Some((goal_l, goal_r)) = as_eq(&clause[0]) else {
                return Err(AletheError {
                    message: format!("step `{id}` `trans` conclusion must be an equality"),
                });
            };
            let mut chain: Vec<(&SExpr, &SExpr)> = Vec::with_capacity(premises.len());
            for p in premises {
                if p.len() != 1 {
                    return Err(AletheError {
                        message: format!("step `{id}` `trans` premise is not a unit clause"),
                    });
                }
                let Some(eq) = as_eq(&p[0]) else {
                    return Err(AletheError {
                        message: format!("step `{id}` `trans` premise is not an equality"),
                    });
                };
                chain.push(eq);
            }
            let mut cur = chain[0].1;
            let start = chain[0].0;
            for &(l, r) in &chain[1..] {
                if l != cur {
                    return Err(AletheError {
                        message: format!("step `{id}` `trans` equality chain is disconnected"),
                    });
                }
                cur = r;
            }
            if start == goal_l && cur == goal_r {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `trans` endpoints do not match conclusion"),
                })
            }
        }
        "cong" => {
            if clause.len() != 1 {
                return Err(AletheError {
                    message: format!("step `{id}` `cong` must have a unit equality clause"),
                });
            }
            let Some((lhs, rhs)) = as_eq(&clause[0]) else {
                return Err(AletheError {
                    message: format!("step `{id}` `cong` conclusion must be an equality"),
                });
            };
            let (Some(l_items), Some(r_items)) = (lhs.as_list(), rhs.as_list()) else {
                return Err(AletheError {
                    message: format!("step `{id}` `cong` requires function application terms"),
                });
            };
            if l_items.is_empty() || l_items.len() != r_items.len() || l_items[0] != r_items[0] {
                return Err(AletheError {
                    message: format!("step `{id}` `cong` function head/arity mismatch"),
                });
            }
            let mut prem_eqs: BTreeSet<(&SExpr, &SExpr)> = BTreeSet::new();
            for p in premises {
                if p.len() != 1 {
                    return Err(AletheError {
                        message: format!("step `{id}` `cong` premise must be a unit clause"),
                    });
                }
                if let Some((a, b)) = as_eq(&p[0]) {
                    prem_eqs.insert((a, b));
                } else {
                    return Err(AletheError {
                        message: format!("step `{id}` `cong` premise must be an equality"),
                    });
                }
            }
            for (la, ra) in l_items[1..].iter().zip(&r_items[1..]) {
                if la != ra && !prem_eqs.contains(&(la, ra)) {
                    return Err(AletheError {
                        message: format!(
                            "step `{id}` `cong` differing argument is not justified by any premise"
                        ),
                    });
                }
            }
            Ok(rule)
        }
        "false" => {
            if clause.len() == 1 && as_not(&clause[0]).and_then(SExpr::as_atom) == Some("false") {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `false` rule must derive `(not false)`"),
                })
            }
        }
        "true" => {
            if clause.len() == 1 && clause[0].as_atom() == Some("true") {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `true` rule must derive `true`"),
                })
            }
        }
        "not_not" => {
            if clause.len() == 2
                && let Some(n1) = as_not(&clause[0])
                && let Some(n2) = as_not(n1)
                && let Some(inner) = as_not(n2)
                && inner == &clause[1]
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_not` failed structural check"),
                })
            }
        }
        "reordering" => {
            if premises.len() == 1 && multiset_eq(premises[0], clause) {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!(
                        "step `{id}` `reordering` is not a permutation of its premise"
                    ),
                })
            }
        }
        "contraction" | "dupl_elim" => {
            if premises.len() == 1 {
                let pset: BTreeSet<&SExpr> = premises[0].iter().collect();
                let cset: BTreeSet<&SExpr> = clause.iter().collect();
                if pset == cset {
                    return Ok(rule);
                }
            }
            Err(AletheError {
                message: format!("step `{id}` `{rule}` changed the literal set of its premise"),
            })
        }
        "and" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some((SmtOp::And, args)) = sexpr_head_op(&premises[0][0])
                && args.contains(&clause[0])
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `and` elimination failed"),
                })
            }
        }
        "and_pos" => {
            if clause.len() == 2
                && let Some(inner) = as_not(&clause[0])
                && let Some((SmtOp::And, args)) = sexpr_head_op(inner)
                && args.contains(&clause[1])
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `and_pos` failed structural check"),
                })
            }
        }
        "and_neg" => {
            if clause.len() >= 2
                && let Some((SmtOp::And, args)) = sexpr_head_op(&clause[0])
                && clause.len() == args.len() + 1
                && args
                    .iter()
                    .zip(&clause[1..])
                    .all(|(a, lit)| as_not(lit) == Some(a))
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `and_neg` failed structural check"),
                })
            }
        }
        "not_and" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((SmtOp::And, args)) = sexpr_head_op(inner)
                && clause.len() == args.len()
                && args
                    .iter()
                    .zip(clause)
                    .all(|(a, lit)| as_not(lit) == Some(a))
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_and` failed structural check"),
                })
            }
        }
        "or" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && let Some((SmtOp::Or, args)) = sexpr_head_op(&premises[0][0])
                && args == clause
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `or` elimination failed"),
                })
            }
        }
        "or_pos" => {
            if clause.len() >= 2
                && let Some(inner) = as_not(&clause[0])
                && let Some((SmtOp::Or, args)) = sexpr_head_op(inner)
                && args == &clause[1..]
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `or_pos` failed structural check"),
                })
            }
        }
        "or_neg" => {
            if clause.len() == 2
                && let Some((SmtOp::Or, args)) = sexpr_head_op(&clause[0])
                && let Some(neg_target) = as_not(&clause[1])
                && args.contains(neg_target)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `or_neg` failed structural check"),
                })
            }
        }
        "not_or" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((SmtOp::Or, args)) = sexpr_head_op(inner)
                && let Some(neg_target) = as_not(&clause[0])
                && args.contains(neg_target)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_or` failed structural check"),
                })
            }
        }
        "implies" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some((SmtOp::Implies, [a, b])) = sexpr_head_op(&premises[0][0])
                && as_not(&clause[0]) == Some(a)
                && &clause[1] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `implies` failed structural check"),
                })
            }
        }
        "implies_pos" => {
            if clause.len() == 3
                && let Some(inner) = as_not(&clause[0])
                && let Some((SmtOp::Implies, [a, b])) = sexpr_head_op(inner)
                && as_not(&clause[1]) == Some(a)
                && &clause[2] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `implies_pos` failed structural check"),
                })
            }
        }
        "implies_neg1" => {
            if clause.len() == 2
                && let Some((SmtOp::Implies, [a, _])) = sexpr_head_op(&clause[0])
                && &clause[1] == a
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `implies_neg1` failed structural check"),
                })
            }
        }
        "implies_neg2" => {
            if clause.len() == 2
                && let Some((SmtOp::Implies, [_, b])) = sexpr_head_op(&clause[0])
                && as_not(&clause[1]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `implies_neg2` failed structural check"),
                })
            }
        }
        "not_implies1" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((SmtOp::Implies, [a, _])) = sexpr_head_op(inner)
                && &clause[0] == a
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_implies1` failed structural check"),
                })
            }
        }
        "not_implies2" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 1
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((SmtOp::Implies, [_, b])) = sexpr_head_op(inner)
                && as_not(&clause[0]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_implies2` failed structural check"),
                })
            }
        }
        "equiv1" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some((a, b)) = as_eq(&premises[0][0])
                && as_not(&clause[0]) == Some(a)
                && &clause[1] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv1` failed structural check"),
                })
            }
        }
        "equiv2" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some((a, b)) = as_eq(&premises[0][0])
                && &clause[0] == a
                && as_not(&clause[1]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv2` failed structural check"),
                })
            }
        }
        "not_equiv1" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((a, b)) = as_eq(inner)
                && &clause[0] == a
                && &clause[1] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_equiv1` failed structural check"),
                })
            }
        }
        "not_equiv2" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some(inner) = as_not(&premises[0][0])
                && let Some((a, b)) = as_eq(inner)
                && as_not(&clause[0]) == Some(a)
                && as_not(&clause[1]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `not_equiv2` failed structural check"),
                })
            }
        }
        "equiv_pos1" => {
            if clause.len() == 3
                && let Some(inner) = as_not(&clause[0])
                && let Some((a, b)) = as_eq(inner)
                && &clause[1] == a
                && as_not(&clause[2]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv_pos1` failed structural check"),
                })
            }
        }
        "equiv_pos2" => {
            if clause.len() == 3
                && let Some(inner) = as_not(&clause[0])
                && let Some((a, b)) = as_eq(inner)
                && as_not(&clause[1]) == Some(a)
                && &clause[2] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv_pos2` failed structural check"),
                })
            }
        }
        "equiv_neg1" => {
            if clause.len() == 3
                && let Some((a, b)) = as_eq(&clause[0])
                && as_not(&clause[1]) == Some(a)
                && as_not(&clause[2]) == Some(b)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv_neg1` failed structural check"),
                })
            }
        }
        "equiv_neg2" => {
            if clause.len() == 3
                && let Some((a, b)) = as_eq(&clause[0])
                && &clause[1] == a
                && &clause[2] == b
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `equiv_neg2` failed structural check"),
                })
            }
        }
        "ite1" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some((SmtOp::Ite, [c, _, e])) = sexpr_head_op(&premises[0][0])
                && &clause[0] == c
                && &clause[1] == e
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite1` failed structural check"),
                })
            }
        }
        "ite2" => {
            if premises.len() == 1
                && premises[0].len() == 1
                && clause.len() == 2
                && let Some((SmtOp::Ite, [c, t, _])) = sexpr_head_op(&premises[0][0])
                && as_not(&clause[0]) == Some(c)
                && &clause[1] == t
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite2` failed structural check"),
                })
            }
        }
        "ite_pos1" => {
            if clause.len() == 3
                && let Some(inner) = as_not(&clause[0])
                && let Some((SmtOp::Ite, [c, _, e])) = sexpr_head_op(inner)
                && &clause[1] == c
                && &clause[2] == e
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite_pos1` failed structural check"),
                })
            }
        }
        "ite_pos2" => {
            if clause.len() == 3
                && let Some(inner) = as_not(&clause[0])
                && let Some((SmtOp::Ite, [c, t, _])) = sexpr_head_op(inner)
                && as_not(&clause[1]) == Some(c)
                && &clause[2] == t
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite_pos2` failed structural check"),
                })
            }
        }
        "ite_neg1" => {
            if clause.len() == 3
                && let Some((SmtOp::Ite, [c, _, e])) = sexpr_head_op(&clause[0])
                && &clause[1] == c
                && as_not(&clause[2]) == Some(e)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite_neg1` failed structural check"),
                })
            }
        }
        "ite_neg2" => {
            if clause.len() == 3
                && let Some((SmtOp::Ite, [c, t, _])) = sexpr_head_op(&clause[0])
                && as_not(&clause[1]) == Some(c)
                && as_not(&clause[2]) == Some(t)
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `ite_neg2` failed structural check"),
                })
            }
        }
        "la_mult_pos" => {
            if verify_la_mult(clause, true) {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `la_mult_pos` failed semantic check"),
                })
            }
        }
        "la_mult_neg" => {
            if verify_la_mult(clause, false) {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `la_mult_neg` failed semantic check"),
                })
            }
        }
        "la_totality" => {
            if clause.len() == 2
                && let Some((SmtOp::Le, [a1, b1])) = sexpr_head_op(&clause[0])
                && let Some((SmtOp::Le, [a2, b2])) = sexpr_head_op(&clause[1])
                && a1 == b2
                && b1 == a2
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `la_totality` failed structural check"),
                })
            }
        }
        "la_disequality" => {
            // Exact antisymmetry of `<=`: `(cl (or (= a b) (not (<= a b)) (not (<= b a))))`
            // or `(cl (= a b) (not (<= a b)) (not (<= b a)))`.
            let lits: &[SExpr] = if clause.len() == 1
                && let Some((SmtOp::Or, args)) = sexpr_head_op(&clause[0])
            {
                args
            } else {
                clause
            };
            if lits.len() == 3
                && let Some((ea, eb)) = as_eq(&lits[0])
                && let Some(n1) = as_not(&lits[1])
                && let Some(n2) = as_not(&lits[2])
                && let Some((SmtOp::Le, [a1, b1])) = sexpr_head_op(n1)
                && let Some((SmtOp::Le, [a2, b2])) = sexpr_head_op(n2)
                && a1 == b2
                && b1 == a2
                && ((ea == a1 && eb == b1) || (ea == b1 && eb == a1))
            {
                Ok(rule)
            } else {
                Err(AletheError {
                    message: format!("step `{id}` `la_disequality` failed structural check"),
                })
            }
        }
        "la_generic" => {
            verify_la_generic(id, clause, rule_args, sort_env)?;
            Ok(rule)
        }
        "all_simplify" | "equiv_simplify" | "eq_simplify" | "and_simplify" | "or_simplify"
        | "not_simplify" | "implies_simplify" | "ite_simplify" | "bool_simplify"
        | "arith_simplify" | "sum_simplify" | "prod_simplify" | "minus_simplify"
        | "comp_simplify" | "ac_simp" => {
            if clause.len() == 1
                && let Some((lhs, rhs)) = as_eq(&clause[0])
            {
                let nl = normalize_alethe_term(lhs, sort_env);
                let nr = normalize_alethe_term(rhs, sort_env);
                if nl == nr
                    || check_propositional_equiv(&nl, &nr)
                    || verify_ground_constant_eq(clause)
                {
                    Ok(rule)
                } else {
                    Err(AletheError {
                        message: format!(
                            "step `{id}` `{rule}` failed independent equational normal-form check"
                        ),
                    })
                }
            } else {
                Err(AletheError {
                    message: format!(
                        "step `{id}` `{rule}` failed independent equational normal-form check"
                    ),
                })
            }
        }
        "hole" => {
            // cvc5 1.1.2 emits `:rule hole` for ground constant-folding evaluations (e.g.
            // `(= (> 1 0) true)`) and free-monoid sequence cancellation rewrites.
            // We NEVER trust `:rule hole` blindly: ONLY accept if our independent checked
            // ground evaluator OR our independent equational normalizer proves `lhs == rhs`!
            if verify_ground_constant_eq(clause) {
                Ok("zil_checked_ground_eval")
            } else if clause.len() == 1
                && let Some((lhs, rhs)) = as_eq(&clause[0])
                && normalize_alethe_term(lhs, sort_env) == normalize_alethe_term(rhs, sort_env)
            {
                Ok("zil_checked_algebraic_eq")
            } else {
                Err(AletheError {
                    message: format!(
                        "step `{id}` uses unverified `:rule hole` (rejected in --strict mode)"
                    ),
                })
            }
        }
        other => Err(AletheError {
            message: format!(
                "step `{id}` uses rule `{other}` which has no independent semantic verifier (rejected in --strict mode)"
            ),
        }),
    }
}

/// Semantically verifies chain binary clause resolution:
/// each premise `premises[k]` (`k >= 1`) MUST resolve with the accumulated resolvent on a
/// complementary literal pair `(L, not L)`, and the final resolvent multiset must match `clause`
/// (with no unresolved literals silently dropped!).
fn verify_resolution(id: &str, premises: &[&[SExpr]], clause: &[SExpr]) -> Result<(), AletheError> {
    if premises.len() < 2 {
        return Err(AletheError {
            message: format!("step `{id}` resolution requires at least 2 premises"),
        });
    }

    fn dfs_resolve(
        acc: Vec<SExpr>,
        rest: &[&[SExpr]],
        target: &[SExpr],
        budget: &mut usize,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        if rest.is_empty() {
            return multiset_eq(&acc, target);
        }
        let next = rest[0];
        let tail = &rest[1..];
        let mut tried_pairs: BTreeSet<(&SExpr, &SExpr)> = BTreeSet::new();
        for (i, a) in acc.iter().enumerate() {
            for (j, b) in next.iter().enumerate() {
                if is_complement(a, b) && tried_pairs.insert((a, b)) {
                    let mut combined = Vec::with_capacity(acc.len() + next.len() - 2);
                    for (ai, lit) in acc.iter().enumerate() {
                        if ai != i {
                            combined.push(lit.clone());
                        }
                    }
                    for (bi, lit) in next.iter().enumerate() {
                        if bi != j {
                            combined.push(lit.clone());
                        }
                    }
                    if dfs_resolve(combined, tail, target, budget) {
                        return true;
                    }
                }
            }
        }
        false
    }

    let mut budget = 512usize;
    if dfs_resolve(premises[0].to_vec(), &premises[1..], clause, &mut budget) {
        Ok(())
    } else {
        Err(AletheError {
            message: format!(
                "step `{id}` resolution failed: premises do not resolve to claimed clause"
            ),
        })
    }
}

fn multiset_eq(a: &[SExpr], b: &[SExpr]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut sa: Vec<&SExpr> = a.iter().collect();
    let mut sb: Vec<&SExpr> = b.iter().collect();
    sa.sort();
    sb.sort();
    sa == sb
}

/// Checks `la_mult_pos` (`c > 0 && a op b => c*a op c*b`) and
/// `la_mult_neg` (`c < 0 && a op b => c*a flipped(op) c*b`).
fn verify_la_mult(clause: &[SExpr], positive: bool) -> bool {
    let [form] = clause else {
        return false;
    };
    let Some((SmtOp::Implies, [ant, cons])) = sexpr_head_op(form) else {
        return false;
    };
    let Some((SmtOp::And, [sign_lit, rel_lit])) = sexpr_head_op(ant) else {
        return false;
    };
    let expected_sign_op = if positive { SmtOp::Gt } else { SmtOp::Lt };
    let Some((sop, [c_term, zero_term])) = sexpr_head_op(sign_lit) else {
        return false;
    };
    if sop != expected_sign_op || parse_int_const(zero_term) != Some(0) {
        return false;
    }
    let Some((rel_op, [a, b])) = sexpr_head_op(rel_lit) else {
        return false;
    };
    let expected_cons_op = match (rel_op, positive) {
        (SmtOp::Eq, _) => SmtOp::Eq,
        (SmtOp::Lt, true) | (SmtOp::Gt, false) => SmtOp::Lt,
        (SmtOp::Le, true) | (SmtOp::Ge, false) => SmtOp::Le,
        (SmtOp::Gt, true) | (SmtOp::Lt, false) => SmtOp::Gt,
        (SmtOp::Ge, true) | (SmtOp::Le, false) => SmtOp::Ge,
        _ => return false,
    };
    let Some((cons_op, [ca, cb])) = sexpr_head_op(cons) else {
        return false;
    };
    if cons_op != expected_cons_op {
        return false;
    }
    let is_scaled = |prod: &SExpr, factor: &SExpr| -> bool {
        match sexpr_head_op(prod) {
            Some((SmtOp::Mul, [x, y])) => {
                (x == c_term && y == factor) || (y == c_term && x == factor)
            }
            _ => false,
        }
    };
    is_scaled(ca, a) && is_scaled(cb, b)
}

// ---- Exact Checked Rational Linear Polynomial Arithmetic for `la_generic` ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rat {
    num: i128,
    den: i128, // always > 0
}

fn gcd_signed(mut a: i128, mut b: i128) -> i128 {
    a = a.saturating_abs();
    b = b.saturating_abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

impl Rat {
    fn from_int(v: i128) -> Self {
        Self { num: v, den: 1 }
    }
    fn new(num: i128, den: i128) -> Option<Self> {
        if den == 0 {
            return None;
        }
        let (n, d) = if den < 0 {
            (num.checked_neg()?, den.checked_neg()?)
        } else {
            (num, den)
        };
        let g = gcd_signed(n, d);
        Some(Self {
            num: n / g,
            den: d / g,
        })
    }
    fn is_zero(self) -> bool {
        self.num == 0
    }
    fn abs(self) -> Option<Self> {
        Some(Self {
            num: self.num.checked_abs()?,
            den: self.den,
        })
    }
    fn neg(self) -> Option<Self> {
        Some(Self {
            num: self.num.checked_neg()?,
            den: self.den,
        })
    }
    fn add(self, other: Self) -> Option<Self> {
        let g = gcd_signed(self.den, other.den);
        let a = self.num.checked_mul(other.den / g)?;
        let b = other.num.checked_mul(self.den / g)?;
        let den = (self.den / g).checked_mul(other.den)?;
        Self::new(a.checked_add(b)?, den)
    }
    fn mul(self, other: Self) -> Option<Self> {
        let g1 = gcd_signed(self.num, other.den);
        let g2 = gcd_signed(other.num, self.den);
        let n = (self.num / g1).checked_mul(other.num / g2)?;
        let d = (self.den / g2).checked_mul(other.den / g1)?;
        Self::new(n, d)
    }
}

fn parse_rat(e: &SExpr) -> Option<Rat> {
    if let Some(v) = parse_int_const(e) {
        return Some(Rat::from_int(v));
    }
    match sexpr_head_op(e) {
        Some((SmtOp::Sub, [inner])) => parse_rat(inner)?.neg(),
        Some((SmtOp::Div, [a, b])) => {
            let n = parse_int_const(a)?;
            let d = parse_int_const(b)?;
            Rat::new(n, d)
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LinPoly {
    coeffs: BTreeMap<SExpr, Rat>,
    constant: Rat,
}

impl LinPoly {
    fn zero() -> Self {
        Self {
            coeffs: BTreeMap::new(),
            constant: Rat::from_int(0),
        }
    }
    fn from_const(c: Rat) -> Self {
        Self {
            coeffs: BTreeMap::new(),
            constant: c,
        }
    }
    fn from_atom(t: SExpr) -> Self {
        let mut coeffs = BTreeMap::new();
        coeffs.insert(t, Rat::from_int(1));
        Self {
            coeffs,
            constant: Rat::from_int(0),
        }
    }
    fn add_scaled(&mut self, other: &LinPoly, scale: Rat) -> Option<()> {
        self.constant = self.constant.add(other.constant.mul(scale)?)?;
        for (k, &v) in &other.coeffs {
            let delta = v.mul(scale)?;
            let entry = self.coeffs.entry(k.clone()).or_insert(Rat::from_int(0));
            *entry = entry.add(delta)?;
            if entry.is_zero() {
                self.coeffs.remove(k);
            }
        }
        Some(())
    }
    fn is_integer(&self) -> bool {
        self.constant.den == 1 && self.coeffs.values().all(|c| c.den == 1)
    }
    fn make_monic(&self) -> Option<Self> {
        let (_, &lead) = self.coeffs.iter().next()?;
        if lead.is_zero() {
            return None;
        }
        let inv = Rat::new(lead.den, lead.num)?;
        let mut out = LinPoly::zero();
        out.add_scaled(self, inv)?;
        Some(out)
    }
}

fn is_arith_term(e: &SExpr) -> bool {
    if parse_rat(e).is_some() {
        return true;
    }
    matches!(
        sexpr_head_op(e),
        Some((SmtOp::Add | SmtOp::Sub | SmtOp::Mul | SmtOp::SeqLen, _))
    )
}

fn parse_lin_poly(e: &SExpr) -> Option<LinPoly> {
    if let Some(r) = parse_rat(e) {
        return Some(LinPoly::from_const(r));
    }
    match sexpr_head_op(e) {
        Some((SmtOp::Add, args)) if !args.is_empty() => {
            let mut acc = LinPoly::zero();
            for a in args {
                acc.add_scaled(&parse_lin_poly(a)?, Rat::from_int(1))?;
            }
            Some(acc)
        }
        Some((SmtOp::Sub, [a])) => {
            let mut acc = LinPoly::zero();
            acc.add_scaled(&parse_lin_poly(a)?, Rat::from_int(-1))?;
            Some(acc)
        }
        Some((SmtOp::Sub, args)) if args.len() >= 2 => {
            let mut acc = parse_lin_poly(&args[0])?;
            for a in &args[1..] {
                acc.add_scaled(&parse_lin_poly(a)?, Rat::from_int(-1))?;
            }
            Some(acc)
        }
        Some((SmtOp::Mul, args)) if args.len() >= 2 => {
            let mut scalar = Rat::from_int(1);
            let mut non_const: Option<LinPoly> = None;
            for a in args {
                if let Some(r) = parse_rat(a) {
                    scalar = scalar.mul(r)?;
                } else if non_const.is_none() {
                    non_const = Some(parse_lin_poly(a)?);
                } else {
                    return Some(LinPoly::from_atom(e.clone()));
                }
            }
            match non_const {
                Some(p) => {
                    let mut acc = LinPoly::zero();
                    acc.add_scaled(&p, scalar)?;
                    Some(acc)
                }
                None => Some(LinPoly::from_const(scalar)),
            }
        }
        _ => Some(LinPoly::from_atom(e.clone())),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NegRelKind {
    Le, // poly <= 0
    Lt, // poly < 0
    Eq, // poly == 0
}

/// Negates one clause literal into canonical `poly <= 0` / `poly < 0` / `poly == 0`.
fn negate_linear_lit(lit: &SExpr) -> Option<(LinPoly, NegRelKind)> {
    let (negated_clause_lit, is_pos_rel) = match as_not(lit) {
        Some(inner) => (inner, true),
        None => (lit, false),
    };
    let (op, [lhs, rhs]) = sexpr_head_op(negated_clause_lit)? else {
        return None;
    };
    let pl = parse_lin_poly(lhs)?;
    let pr = parse_lin_poly(rhs)?;
    let mut lhs_minus_rhs = pl.clone();
    lhs_minus_rhs.add_scaled(&pr, Rat::from_int(-1))?;
    let mut rhs_minus_lhs = pr;
    rhs_minus_lhs.add_scaled(&pl, Rat::from_int(-1))?;

    match (op, is_pos_rel) {
        // `(not (<= a b))` => negated is `a <= b` => `a - b <= 0`
        (SmtOp::Le, true) => Some((lhs_minus_rhs, NegRelKind::Le)),
        // `(not (< a b))` => negated is `a < b` => `a - b < 0`
        (SmtOp::Lt, true) => Some((lhs_minus_rhs, NegRelKind::Lt)),
        // `(not (>= a b))` => negated is `a >= b` => `b - a <= 0`
        (SmtOp::Ge, true) => Some((rhs_minus_lhs, NegRelKind::Le)),
        // `(not (> a b))` => negated is `a > b` => `b - a < 0`
        (SmtOp::Gt, true) => Some((rhs_minus_lhs, NegRelKind::Lt)),
        // `(not (= a b))` => negated is `a == b` => `a - b == 0`
        (SmtOp::Eq, true) => Some((lhs_minus_rhs, NegRelKind::Eq)),
        // `(<= a b)` => negated is `a > b` => `b - a < 0`
        (SmtOp::Le, false) => Some((rhs_minus_lhs, NegRelKind::Lt)),
        // `(< a b)` => negated is `a >= b` => `b - a <= 0`
        (SmtOp::Lt, false) => Some((rhs_minus_lhs, NegRelKind::Le)),
        // `(>= a b)` => negated is `a < b` => `a - b < 0`
        (SmtOp::Ge, false) => Some((lhs_minus_rhs, NegRelKind::Lt)),
        // `(> a b)` => negated is `a <= b` => `a - b <= 0`
        (SmtOp::Gt, false) => Some((lhs_minus_rhs, NegRelKind::Le)),
        _ => None,
    }
}

/// Semantically verifies Alethe `:rule la_generic :args (c_0 ... c_{k-1})` using exact
/// checked `i128` rational Farkas arithmetic:
/// negates every literal `l_i` into `P_i <= 0` / `P_i < 0` / `P_i == 0`, requires strictly
/// positive multiplier `|c_i| > 0` on every inequality, and checks that all variable
/// coefficients cancel to `0` while the constant term derives a strict contradiction
/// (`const_sum > 0` for `const_sum <= 0`, or `const_sum >= 0` when at least one `< 0` lit is used).
fn verify_la_generic(
    id: &str,
    clause: &[SExpr],
    rule_args: &[SExpr],
    sort_env: &AletheSortEnv,
) -> Result<(), AletheError> {
    if clause.is_empty() || clause.len() != rule_args.len() {
        return Err(AletheError {
            message: format!(
                "step `{id}` `la_generic` requires one multiplier arg per clause literal"
            ),
        });
    }
    let mut base_sum = LinPoly::zero();
    let mut any_strict = false;
    let mut eq_terms: Vec<(LinPoly, Rat)> = Vec::new();
    for (lit, arg) in clause.iter().zip(rule_args) {
        let Some((poly, kind)) = negate_linear_lit(lit) else {
            return Err(AletheError {
                message: format!("step `{id}` `la_generic` contains non-linear literal"),
            });
        };
        let Some(c) = parse_rat(arg) else {
            return Err(AletheError {
                message: format!("step `{id}` `la_generic` has non-rational multiplier `{arg:?}`"),
            });
        };
        if c.is_zero() {
            continue;
        }
        let mut poly = poly;
        match kind {
            NegRelKind::Le => {
                let weight = c.abs().ok_or_else(|| AletheError {
                    message: format!("step `{id}` `la_generic` arithmetic overflow"),
                })?;
                base_sum
                    .add_scaled(&poly, weight)
                    .ok_or_else(|| AletheError {
                        message: format!("step `{id}` `la_generic` arithmetic overflow"),
                    })?;
            }
            NegRelKind::Lt => {
                // Integer tightening `P < 0 <=> P + 1 <= 0` is ONLY sound when EVERY variable
                // and coefficient in `P` is provably `Int` (NEVER tighten `Real` variables!).
                if sort_env.poly_all_int(&poly) {
                    poly.constant =
                        poly.constant
                            .add(Rat::from_int(1))
                            .ok_or_else(|| AletheError {
                                message: format!("step `{id}` `la_generic` arithmetic overflow"),
                            })?;
                } else {
                    any_strict = true;
                }
                let weight = c.abs().ok_or_else(|| AletheError {
                    message: format!("step `{id}` `la_generic` arithmetic overflow"),
                })?;
                base_sum
                    .add_scaled(&poly, weight)
                    .ok_or_else(|| AletheError {
                        message: format!("step `{id}` `la_generic` arithmetic overflow"),
                    })?;
            }
            NegRelKind::Eq => {
                // Because `P == 0` holds for ANY rational multiplier `±c` (positive or negative),
                // store equality terms separately so we handle both `c` and `-c` when cvc5 has
                // pre-scaled an equality via `la_mult_neg`.
                eq_terms.push((poly, c));
            }
        }
    }

    // Check exact Farkas contradiction: `Σ w_i P_i + Σ (±c_j) E_j = K > 0` (or `K == 0 && any_strict`).
    // Inequalities strictly use `w_i >= 0`; equalities may use `+c_j` or `-c_j`.
    let check_sum = |sum: &LinPoly| -> bool {
        sum.coeffs.is_empty() && (sum.constant.num > 0 || (sum.constant.num == 0 && any_strict))
    };

    if eq_terms.len() <= 6 {
        let combos = 1usize << eq_terms.len();
        for mask in 0..combos {
            let mut sum = base_sum.clone();
            let mut overflowed = false;
            for (idx, (poly, c)) in eq_terms.iter().enumerate() {
                let w = if (mask & (1 << idx)) == 0 {
                    *c
                } else {
                    match c.neg() {
                        Some(nw) => nw,
                        None => {
                            overflowed = true;
                            break;
                        }
                    }
                };
                if sum.add_scaled(poly, w).is_none() {
                    overflowed = true;
                    break;
                }
            }
            if !overflowed && check_sum(&sum) {
                return Ok(());
            }
        }
    } else {
        let mut sum = base_sum;
        for (poly, c) in &eq_terms {
            sum.add_scaled(poly, *c).ok_or_else(|| AletheError {
                message: format!("step `{id}` `la_generic` arithmetic overflow"),
            })?;
        }
        if check_sum(&sum) {
            return Ok(());
        }
    }

    Err(AletheError {
        message: format!(
            "step `{id}` `la_generic` Farkas linear combination does not yield a contradiction"
        ),
    })
}

// ---- Sound Algebraic & Boolean Normalizer for `*_simplify` Rules ------------

fn is_empty_seq_expr(e: &SExpr) -> bool {
    match e.as_list() {
        Some([a, b, _]) => a.as_atom() == Some("as") && b.as_atom() == Some("seq.empty"),
        _ => e.as_atom() == Some("\"\""),
    }
}

fn poly_to_canonical_sexpr(p: &LinPoly) -> SExpr {
    if p.coeffs.is_empty() {
        return rat_to_sexpr(p.constant);
    }
    let mut terms: Vec<SExpr> = Vec::new();
    for (var, &c) in &p.coeffs {
        if c == Rat::from_int(1) {
            terms.push(var.clone());
        } else {
            terms.push(SExpr::List(vec![
                SExpr::Atom("*".to_owned()),
                rat_to_sexpr(c),
                var.clone(),
            ]));
        }
    }
    if !p.constant.is_zero() {
        terms.push(rat_to_sexpr(p.constant));
    }
    if terms.len() == 1 {
        terms.pop().expect("len 1")
    } else {
        let mut list = Vec::with_capacity(terms.len() + 1);
        list.push(SExpr::Atom("+".to_owned()));
        list.extend(terms);
        SExpr::List(list)
    }
}

fn rat_to_sexpr(r: Rat) -> SExpr {
    if r.den == 1 {
        if r.num < 0 {
            SExpr::List(vec![
                SExpr::Atom("-".to_owned()),
                SExpr::Atom(r.num.unsigned_abs().to_string()),
            ])
        } else {
            SExpr::Atom(r.num.to_string())
        }
    } else {
        SExpr::List(vec![
            SExpr::Atom("/".to_owned()),
            rat_to_sexpr(Rat::from_int(r.num)),
            SExpr::Atom(r.den.to_string()),
        ])
    }
}

/// Sound, checked-arithmetic equational normalizer covering ONLY verified identities:
/// - Linear arithmetic polynomial normal form (`+`, `-`, `*` by constants)
/// - Canonical arithmetic comparisons (`<=`, `>=`, `<`, `>` reduced to `(>= poly 0)` / `(not (>= poly 0))`)
/// - Sequence concatenation associativity & empty-sequence identity (`seq.++`)
/// - Sound propositional identities (`not`, `and`, `or`, `=>`, `=`, `ite`)
fn normalize_alethe_term(e: &SExpr, sort_env: &AletheSortEnv) -> SExpr {
    let mut cur = e.clone();
    for _ in 0..8 {
        let next = normalize_alethe_once(&cur, sort_env);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn normalize_alethe_once(e: &SExpr, sort_env: &AletheSortEnv) -> SExpr {
    let SExpr::List(items) = e else {
        return e.clone();
    };
    if items.is_empty() {
        return e.clone();
    }
    let norm_args: Vec<SExpr> = items[1..]
        .iter()
        .map(|a| normalize_alethe_once(a, sort_env))
        .collect();
    let Some(head_str) = items[0].as_atom() else {
        let mut rebuilt = vec![normalize_alethe_once(&items[0], sort_env)];
        rebuilt.extend(norm_args);
        return SExpr::List(rebuilt);
    };
    let Some(op) = parse_smt_op(head_str) else {
        let mut rebuilt = vec![items[0].clone()];
        rebuilt.extend(norm_args);
        return SExpr::List(rebuilt);
    };

    match op {
        SmtOp::Add | SmtOp::Sub | SmtOp::Mul => {
            let mut rebuilt = vec![items[0].clone()];
            rebuilt.extend(norm_args);
            let candidate = SExpr::List(rebuilt);
            if let Some(poly) = parse_lin_poly(&candidate) {
                poly_to_canonical_sexpr(&poly)
            } else {
                candidate
            }
        }
        SmtOp::Le | SmtOp::Ge | SmtOp::Lt | SmtOp::Gt if norm_args.len() == 2 => {
            if let (Some(pl), Some(pr)) =
                (parse_lin_poly(&norm_args[0]), parse_lin_poly(&norm_args[1]))
            {
                // Reduce linear inequalities to canonical `(>= diff 0)` using exact
                // integer tightening (`a < b <=> b - a - 1 >= 0`) ONLY when ALL symbols in
                // `diff` are provably `Int` (NEVER tighten `Real` variables!).
                let (first, second, strict_int) = match op {
                    SmtOp::Le => (pr, pl, false),
                    SmtOp::Ge => (pl, pr, false),
                    SmtOp::Lt => (pr, pl, true),
                    SmtOp::Gt => (pl, pr, true),
                    _ => unreachable!(),
                };
                let mut diff = first;
                if diff.add_scaled(&second, Rat::from_int(-1)).is_some() {
                    if strict_int && sort_env.poly_all_int(&diff) {
                        if diff
                            .add_scaled(&LinPoly::from_const(Rat::from_int(-1)), Rat::from_int(1))
                            .is_none()
                        {
                            return SExpr::List(vec![
                                items[0].clone(),
                                norm_args[0].clone(),
                                norm_args[1].clone(),
                            ]);
                        }
                        if diff.coeffs.is_empty() {
                            return SExpr::Atom(
                                if diff.constant.num >= 0 {
                                    "true"
                                } else {
                                    "false"
                                }
                                .to_owned(),
                            );
                        }
                        return SExpr::List(vec![
                            SExpr::Atom(">=".to_owned()),
                            poly_to_canonical_sexpr(&diff),
                            SExpr::Atom("0".to_owned()),
                        ]);
                    }
                    if diff.coeffs.is_empty() {
                        let holds = if strict_int {
                            diff.constant.num > 0
                        } else {
                            diff.constant.num >= 0
                        };
                        return SExpr::Atom(if holds { "true" } else { "false" }.to_owned());
                    }
                    if strict_int {
                        let mut neg_diff = LinPoly::from_const(Rat::from_int(0));
                        if neg_diff.add_scaled(&diff, Rat::from_int(-1)).is_some() {
                            return mk_not(SExpr::List(vec![
                                SExpr::Atom(">=".to_owned()),
                                poly_to_canonical_sexpr(&neg_diff),
                                SExpr::Atom("0".to_owned()),
                            ]));
                        }
                    } else {
                        return SExpr::List(vec![
                            SExpr::Atom(">=".to_owned()),
                            poly_to_canonical_sexpr(&diff),
                            SExpr::Atom("0".to_owned()),
                        ]);
                    }
                }
            }
            SExpr::List(vec![
                items[0].clone(),
                norm_args[0].clone(),
                norm_args[1].clone(),
            ])
        }
        SmtOp::Not if norm_args.len() == 1 => {
            let inner = &norm_args[0];
            if inner.as_atom() == Some("true") {
                SExpr::Atom("false".to_owned())
            } else if inner.as_atom() == Some("false") {
                SExpr::Atom("true".to_owned())
            } else if let Some(inner2) = as_not(inner) {
                inner2.clone()
            } else if let Some((SmtOp::Ge, [lhs, rhs])) = sexpr_head_op(inner)
                && parse_int_const(rhs) == Some(0)
                && let Some(p) = parse_lin_poly(lhs)
                && sort_env.poly_all_int(&p)
            {
                // Exact integer involution: `not (P >= 0)  <=>  (-P - 1) >= 0` (Int-only!).
                let mut neg_p = LinPoly::from_const(Rat::from_int(-1));
                if neg_p.add_scaled(&p, Rat::from_int(-1)).is_some() {
                    if neg_p.coeffs.is_empty() {
                        return SExpr::Atom(
                            if neg_p.constant.num >= 0 {
                                "true"
                            } else {
                                "false"
                            }
                            .to_owned(),
                        );
                    }
                    return SExpr::List(vec![
                        SExpr::Atom(">=".to_owned()),
                        poly_to_canonical_sexpr(&neg_p),
                        SExpr::Atom("0".to_owned()),
                    ]);
                }
                mk_not(inner.clone())
            } else {
                mk_not(inner.clone())
            }
        }
        SmtOp::Eq if norm_args.len() == 2 => {
            let a = &norm_args[0];
            let b = &norm_args[1];
            if a == b {
                return SExpr::Atom("true".to_owned());
            }
            if is_complement(a, b) {
                return SExpr::Atom("false".to_owned());
            }
            if a.as_atom() == Some("true") {
                return b.clone();
            }
            if b.as_atom() == Some("true") {
                return a.clone();
            }
            if a.as_atom() == Some("false") {
                return normalize_alethe_once(&mk_not(b.clone()), sort_env);
            }
            if b.as_atom() == Some("false") {
                return normalize_alethe_once(&mk_not(a.clone()), sort_env);
            }
            if let (Some(va), Some(vb)) = (eval_ground_sexpr(a), eval_ground_sexpr(b)) {
                return SExpr::Atom(if va == vb { "true" } else { "false" }.to_owned());
            }
            // Linear arithmetic equality canonicalization: `a = b` <=> `monic(a - b) = 0`.
            if (is_arith_term(a) || is_arith_term(b))
                && let (Some(pa), Some(pb)) = (parse_lin_poly(a), parse_lin_poly(b))
            {
                let mut diff = pa;
                if diff.add_scaled(&pb, Rat::from_int(-1)).is_some() {
                    if diff.coeffs.is_empty() {
                        return SExpr::Atom(
                            if diff.constant.is_zero() {
                                "true"
                            } else {
                                "false"
                            }
                            .to_owned(),
                        );
                    }
                    if let Some(monic) = diff.make_monic() {
                        return SExpr::List(vec![
                            SExpr::Atom("=".to_owned()),
                            poly_to_canonical_sexpr(&monic),
                            SExpr::Atom("0".to_owned()),
                        ]);
                    }
                }
            }
            // Sound free-monoid sequence cancellation:
            //   `(seq.++ a x) = (seq.++ a y)` <=> `x = y`
            //   `(seq.++ x b) = (seq.++ y b)` <=> `x = y`
            let is_seq_shape = |x: &SExpr| {
                is_empty_seq_expr(x)
                    || matches!(
                        sexpr_head_op(x),
                        Some((SmtOp::SeqConcat | SmtOp::SeqUnit | SmtOp::SeqExtract, _))
                    )
            };
            if is_seq_shape(a) || is_seq_shape(b) {
                let pa = flatten_seq_concat(a);
                let pb = flatten_seq_concat(b);
                let mut l = 0;
                while l < pa.len() && l < pb.len() && pa[l] == pb[l] {
                    l += 1;
                }
                let mut ra = pa.len();
                let mut rb = pb.len();
                while ra > l && rb > l && pa[ra - 1] == pb[rb - 1] {
                    ra -= 1;
                    rb -= 1;
                }
                if l > 0 || ra < pa.len() || rb < pb.len() {
                    let na = rebuild_seq_concat(&pa[l..ra]);
                    let nb = rebuild_seq_concat(&pb[l..rb]);
                    return normalize_alethe_once(
                        &SExpr::List(vec![SExpr::Atom("=".to_owned()), na, nb]),
                        sort_env,
                    );
                }
            }
            let (lo, hi) = if a <= b {
                (a.clone(), b.clone())
            } else {
                (b.clone(), a.clone())
            };
            SExpr::List(vec![SExpr::Atom("=".to_owned()), lo, hi])
        }
        SmtOp::And => {
            let mut flat = Vec::new();
            for a in norm_args {
                if a.as_atom() == Some("false") {
                    return SExpr::Atom("false".to_owned());
                }
                if a.as_atom() == Some("true") {
                    continue;
                }
                if let Some((SmtOp::And, sub)) = sexpr_head_op(&a) {
                    flat.extend(sub.iter().cloned());
                } else {
                    flat.push(a);
                }
            }
            flat.sort();
            flat.dedup();
            // Exact total-order antisymmetry: `(>= p 0) ∧ (>= (-p) 0)  <=>  (monic(p) = 0)`.
            if flat.len() == 2
                && let Some((SmtOp::Ge, [lhs0, rhs0])) = sexpr_head_op(&flat[0])
                && let Some((SmtOp::Ge, [lhs1, rhs1])) = sexpr_head_op(&flat[1])
                && parse_int_const(rhs0) == Some(0)
                && parse_int_const(rhs1) == Some(0)
                && let (Some(p0), Some(p1)) = (parse_lin_poly(lhs0), parse_lin_poly(lhs1))
            {
                let mut sum = p0.clone();
                if sum.add_scaled(&p1, Rat::from_int(1)).is_some()
                    && sum.coeffs.is_empty()
                    && sum.constant.is_zero()
                    && let Some(monic) = p0.make_monic()
                {
                    return SExpr::List(vec![
                        SExpr::Atom("=".to_owned()),
                        poly_to_canonical_sexpr(&monic),
                        SExpr::Atom("0".to_owned()),
                    ]);
                }
            }
            if flat.is_empty() {
                SExpr::Atom("true".to_owned())
            } else if flat.len() == 1 {
                flat.pop().expect("len 1")
            } else {
                let mut list = vec![SExpr::Atom("and".to_owned())];
                list.extend(flat);
                SExpr::List(list)
            }
        }
        SmtOp::Or => {
            let mut flat = Vec::new();
            for a in norm_args {
                if a.as_atom() == Some("true") {
                    return SExpr::Atom("true".to_owned());
                }
                if a.as_atom() == Some("false") {
                    continue;
                }
                if let Some((SmtOp::Or, sub)) = sexpr_head_op(&a) {
                    flat.extend(sub.iter().cloned());
                } else {
                    flat.push(a);
                }
            }
            flat.sort();
            flat.dedup();
            if flat.is_empty() {
                SExpr::Atom("false".to_owned())
            } else if flat.len() == 1 {
                flat.pop().expect("len 1")
            } else {
                let mut list = vec![SExpr::Atom("or".to_owned())];
                list.extend(flat);
                SExpr::List(list)
            }
        }
        SmtOp::Implies if norm_args.len() == 2 => {
            let rewritten = SExpr::List(vec![
                SExpr::Atom("or".to_owned()),
                mk_not(norm_args[0].clone()),
                norm_args[1].clone(),
            ]);
            normalize_alethe_once(&rewritten, sort_env)
        }
        SmtOp::Ite if norm_args.len() == 3 => {
            let (c, t, f) = (&norm_args[0], &norm_args[1], &norm_args[2]);
            if c.as_atom() == Some("true") {
                t.clone()
            } else if c.as_atom() == Some("false") {
                f.clone()
            } else if t == f {
                t.clone()
            } else if t.as_atom() == Some("true") && f.as_atom() == Some("false") {
                c.clone()
            } else if t.as_atom() == Some("false") && f.as_atom() == Some("true") {
                normalize_alethe_once(&mk_not(c.clone()), sort_env)
            } else {
                SExpr::List(vec![
                    SExpr::Atom("ite".to_owned()),
                    c.clone(),
                    t.clone(),
                    f.clone(),
                ])
            }
        }
        SmtOp::SeqConcat => {
            let mut flat = Vec::new();
            for a in norm_args {
                if is_empty_seq_expr(&a) {
                    continue;
                }
                if let Some((SmtOp::SeqConcat, sub)) = sexpr_head_op(&a) {
                    flat.extend(sub.iter().cloned());
                } else {
                    flat.push(a);
                }
            }
            if flat.is_empty() {
                SExpr::List(vec![
                    SExpr::Atom("as".to_owned()),
                    SExpr::Atom("seq.empty".to_owned()),
                    SExpr::List(vec![
                        SExpr::Atom("Seq".to_owned()),
                        SExpr::Atom("Int".to_owned()),
                    ]),
                ])
            } else if flat.len() == 1 {
                flat.pop().expect("len 1")
            } else {
                let mut list = vec![SExpr::Atom("seq.++".to_owned())];
                list.extend(flat);
                SExpr::List(list)
            }
        }
        SmtOp::SeqPrefixOf if norm_args.len() == 2 => {
            // Exact SMT-LIB definition: `(seq.prefixof a b) <=> (= a (seq.extract b 0 (seq.len a)))`
            let a = &norm_args[0];
            let b = &norm_args[1];
            let len_a = SExpr::List(vec![SExpr::Atom("seq.len".to_owned()), a.clone()]);
            let sub = SExpr::List(vec![
                SExpr::Atom("seq.extract".to_owned()),
                b.clone(),
                SExpr::Atom("0".to_owned()),
                len_a,
            ]);
            normalize_alethe_once(
                &SExpr::List(vec![SExpr::Atom("=".to_owned()), a.clone(), sub]),
                sort_env,
            )
        }
        SmtOp::SeqLen if norm_args.len() == 1 => {
            let inner = &norm_args[0];
            if is_empty_seq_expr(inner) {
                SExpr::Atom("0".to_owned())
            } else if matches!(sexpr_head_op(inner), Some((SmtOp::SeqUnit, [_]))) {
                SExpr::Atom("1".to_owned())
            } else if let Some((SmtOp::SeqConcat, parts)) = sexpr_head_op(inner) {
                // Exact homomorphism: `len(a ++ b ++ ...) = len(a) + len(b) + ...`
                let mut sum_list = vec![SExpr::Atom("+".to_owned())];
                for p in parts {
                    sum_list.push(normalize_alethe_once(
                        &SExpr::List(vec![SExpr::Atom("seq.len".to_owned()), p.clone()]),
                        sort_env,
                    ));
                }
                normalize_alethe_once(&SExpr::List(sum_list), sort_env)
            } else {
                SExpr::List(vec![SExpr::Atom("seq.len".to_owned()), inner.clone()])
            }
        }
        SmtOp::SeqExtract if norm_args.len() == 3 => {
            let (s, start, len) = (&norm_args[0], &norm_args[1], &norm_args[2]);
            let start_zero = parse_int_const(start) == Some(0);
            if parse_int_const(len) == Some(0) || is_empty_seq_expr(s) {
                return rebuild_seq_concat(&[]);
            }
            if start_zero {
                let s_parts = flatten_seq_concat(s);
                if let Some(len_poly) = parse_lin_poly(len) {
                    // Check if `len` equals `sum_{i=0..k} seq.len(s_parts[i])` for some prefix `k`!
                    let mut prefix_poly = LinPoly::zero();
                    for (idx, part) in s_parts.iter().enumerate() {
                        let part_len = normalize_alethe_once(
                            &SExpr::List(vec![SExpr::Atom("seq.len".to_owned()), part.clone()]),
                            sort_env,
                        );
                        let Some(pp) = parse_lin_poly(&part_len) else {
                            break;
                        };
                        if prefix_poly.add_scaled(&pp, Rat::from_int(1)).is_none() {
                            break;
                        }
                        if prefix_poly == len_poly {
                            return rebuild_seq_concat(&s_parts[..=idx]);
                        }
                    }
                }
            }
            SExpr::List(vec![
                SExpr::Atom("seq.extract".to_owned()),
                s.clone(),
                start.clone(),
                len.clone(),
            ])
        }
        _ => {
            let mut rebuilt = vec![items[0].clone()];
            rebuilt.extend(norm_args);
            SExpr::List(rebuilt)
        }
    }
}

fn rebuild_seq_concat(parts: &[SExpr]) -> SExpr {
    if parts.is_empty() {
        SExpr::List(vec![
            SExpr::Atom("as".to_owned()),
            SExpr::Atom("seq.empty".to_owned()),
            SExpr::List(vec![
                SExpr::Atom("Seq".to_owned()),
                SExpr::Atom("Int".to_owned()),
            ]),
        ])
    } else if parts.len() == 1 {
        parts[0].clone()
    } else {
        let mut list = vec![SExpr::Atom("seq.++".to_owned())];
        list.extend(parts.iter().cloned());
        SExpr::List(list)
    }
}

fn flatten_seq_concat(e: &SExpr) -> Vec<SExpr> {
    if is_empty_seq_expr(e) {
        return Vec::new();
    }
    if let Some((SmtOp::SeqConcat, args)) = sexpr_head_op(e) {
        let mut out = Vec::new();
        for a in args {
            out.extend(flatten_seq_concat(a));
        }
        out
    } else {
        vec![e.clone()]
    }
}

/// Sound exact Boolean truth-table equivalence checker for propositional formulas over
/// at most 8 distinct atomic subterms (handles De Morgan, Boolean `ite`, distributivity,
/// absorption, `=>`, `=`, `not`, `and`, `or`).
fn check_propositional_equiv(a: &SExpr, b: &SExpr) -> bool {
    fn collect_atoms(e: &SExpr, out: &mut Vec<SExpr>) -> bool {
        if let Some(at) = e.as_atom()
            && (at == "true" || at == "false")
        {
            return true;
        }
        if let Some((op, args)) = sexpr_head_op(e) {
            match op {
                SmtOp::Not if args.len() == 1 => return collect_atoms(&args[0], out),
                SmtOp::And | SmtOp::Or => {
                    return args.iter().all(|x| collect_atoms(x, out));
                }
                SmtOp::Implies if args.len() == 2 => {
                    return collect_atoms(&args[0], out) && collect_atoms(&args[1], out);
                }
                SmtOp::Ite
                    if args.len() == 3 && is_prop_expr(&args[1]) && is_prop_expr(&args[2]) =>
                {
                    return collect_atoms(&args[0], out)
                        && collect_atoms(&args[1], out)
                        && collect_atoms(&args[2], out);
                }
                SmtOp::Eq
                    if args.len() == 2 && is_prop_expr(&args[0]) && is_prop_expr(&args[1]) =>
                {
                    return collect_atoms(&args[0], out) && collect_atoms(&args[1], out);
                }
                _ => {}
            }
        }
        if !out.contains(e) {
            if out.len() >= 8 {
                return false;
            }
            out.push(e.clone());
        }
        true
    }
    fn is_prop_expr(e: &SExpr) -> bool {
        if let Some(at) = e.as_atom()
            && (at == "true" || at == "false")
        {
            return true;
        }
        if let Some((op, _)) = sexpr_head_op(e) {
            matches!(
                op,
                SmtOp::Not
                    | SmtOp::And
                    | SmtOp::Or
                    | SmtOp::Implies
                    | SmtOp::Eq
                    | SmtOp::Lt
                    | SmtOp::Le
                    | SmtOp::Gt
                    | SmtOp::Ge
                    | SmtOp::SeqPrefixOf
                    | SmtOp::SeqContains
            )
        } else {
            false
        }
    }
    fn eval_prop(e: &SExpr, atoms: &[SExpr], mask: u32) -> Option<bool> {
        if let Some(at) = e.as_atom() {
            if at == "true" {
                return Some(true);
            }
            if at == "false" {
                return Some(false);
            }
        }
        if let Some(idx) = atoms.iter().position(|x| x == e) {
            return Some(((mask >> idx) & 1) != 0);
        }
        let (op, args) = sexpr_head_op(e)?;
        match op {
            SmtOp::Not if args.len() == 1 => Some(!eval_prop(&args[0], atoms, mask)?),
            SmtOp::And => {
                for x in args {
                    if !eval_prop(x, atoms, mask)? {
                        return Some(false);
                    }
                }
                Some(true)
            }
            SmtOp::Or => {
                for x in args {
                    if eval_prop(x, atoms, mask)? {
                        return Some(true);
                    }
                }
                Some(false)
            }
            SmtOp::Implies if args.len() == 2 => {
                Some(!eval_prop(&args[0], atoms, mask)? || eval_prop(&args[1], atoms, mask)?)
            }
            SmtOp::Ite if args.len() == 3 => {
                if eval_prop(&args[0], atoms, mask)? {
                    eval_prop(&args[1], atoms, mask)
                } else {
                    eval_prop(&args[2], atoms, mask)
                }
            }
            SmtOp::Eq if args.len() == 2 => {
                Some(eval_prop(&args[0], atoms, mask)? == eval_prop(&args[1], atoms, mask)?)
            }
            _ => None,
        }
    }

    let mut atoms = Vec::new();
    if !collect_atoms(a, &mut atoms) || !collect_atoms(b, &mut atoms) {
        return false;
    }
    // Must contain at least one boolean connective (avoid treating unrelated non-bool atoms as equivalent).
    if atoms.len() == 2 && (&atoms[0] == a || &atoms[1] == a) && (&atoms[0] == b || &atoms[1] == b)
    {
        return false;
    }
    let total = 1u32 << atoms.len();
    for mask in 0..total {
        let va = eval_prop(a, &atoms, mask);
        let vb = eval_prop(b, &atoms, mask);
        if va.is_none() || va != vb {
            return false;
        }
    }
    true
}

fn parse_int_const(e: &SExpr) -> Option<i128> {
    match e {
        SExpr::Atom(s) => s.parse::<i128>().ok(),
        SExpr::List(items) if items.len() == 2 => {
            let head = items[0].as_atom()?;
            if is_b1(head.as_bytes(), b'-') {
                parse_int_const(&items[1])?.checked_neg()
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroundVal {
    Int(i128),
    Bool(bool),
}

/// Independently verifies that a unit clause is a sound ground constant-folding equality
/// `(= lhs rhs)` using checked `i128` arithmetic (zero unverified solver trust).
fn verify_ground_constant_eq(clause: &[SExpr]) -> bool {
    let [eq_form] = clause else {
        return false;
    };
    let Some((lhs, rhs)) = as_eq(eq_form) else {
        return false;
    };
    match (eval_ground_sexpr(lhs), eval_ground_sexpr(rhs)) {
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
        SExpr::List(_) => {
            let (op, args) = sexpr_head_op(e)?;
            match (op, args) {
                (SmtOp::Sub, [a]) => {
                    let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                        return None;
                    };
                    v.checked_neg().map(GroundVal::Int)
                }
                (SmtOp::Sub, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    x.checked_sub(y).map(GroundVal::Int)
                }
                (SmtOp::Add, xs) if !xs.is_empty() => {
                    let mut acc: i128 = 0;
                    for a in xs {
                        let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        acc = acc.checked_add(v)?;
                    }
                    Some(GroundVal::Int(acc))
                }
                (SmtOp::Mul, xs) if !xs.is_empty() => {
                    let mut acc: i128 = 1;
                    for a in xs {
                        let GroundVal::Int(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        acc = acc.checked_mul(v)?;
                    }
                    Some(GroundVal::Int(acc))
                }
                (SmtOp::IntDiv, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    if y == 0 {
                        return None;
                    }
                    // Exact SMT-LIB Euclidean integer division:
                    // `0 <= r < |y|` and `x = y * q + r`.
                    let abs_y = y.checked_abs()?;
                    let r = x.rem_euclid(abs_y);
                    let q = x.checked_sub(r)?.checked_div(y)?;
                    Some(GroundVal::Int(q))
                }
                (SmtOp::IntMod, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    if y == 0 {
                        return None;
                    }
                    let abs_y = y.checked_abs()?;
                    Some(GroundVal::Int(x.rem_euclid(abs_y)))
                }
                (SmtOp::Ite, [c, t, f]) => {
                    let GroundVal::Bool(b) = eval_ground_sexpr(c)? else {
                        return None;
                    };
                    if b {
                        eval_ground_sexpr(t)
                    } else {
                        eval_ground_sexpr(f)
                    }
                }
                (SmtOp::Lt, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x < y))
                }
                (SmtOp::Le, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x <= y))
                }
                (SmtOp::Gt, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x > y))
                }
                (SmtOp::Ge, [a, b]) => {
                    let (GroundVal::Int(x), GroundVal::Int(y)) =
                        (eval_ground_sexpr(a)?, eval_ground_sexpr(b)?)
                    else {
                        return None;
                    };
                    Some(GroundVal::Bool(x >= y))
                }
                (SmtOp::Eq, [a, b]) => Some(GroundVal::Bool(
                    eval_ground_sexpr(a)? == eval_ground_sexpr(b)?,
                )),
                (SmtOp::Not, [a]) => {
                    let GroundVal::Bool(v) = eval_ground_sexpr(a)? else {
                        return None;
                    };
                    Some(GroundVal::Bool(!v))
                }
                (SmtOp::And, xs) => {
                    let mut res = true;
                    for a in xs {
                        let GroundVal::Bool(v) = eval_ground_sexpr(a)? else {
                            return None;
                        };
                        res &= v;
                    }
                    Some(GroundVal::Bool(res))
                }
                (SmtOp::Or, xs) => {
                    let mut res = false;
                    for a in xs {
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
    fn p0_3_semantic_alethe_rejects_invalid_resolution_forged_assumes_and_bad_rules() {
        let valid = r#"
unsat
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
        let rep = verify_alethe_proof(valid, &["(= x 1)".to_owned(), "(not (= x 1))".to_owned()])
            .expect("valid resolution proof accepted");
        assert_eq!(rep.assumptions, 2);
        assert_eq!(rep.steps, 1);

        // Counterexample: `x = 1` and `x >= 0` do NOT resolve to `(cl)`!
        let invalid_res = r#"
(assume a0 (= x 1))
(assume a1 (>= x 0))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
        assert!(
            verify_alethe_proof(invalid_res, &["(= x 1)".to_owned(), "(>= x 0)".to_owned()])
                .is_err(),
            "invalid resolution `(= x 1), (>= x 0) => (cl)` MUST be rejected!"
        );

        // Forged assumption content (same count = 2, wrong formula!) MUST be rejected!
        let forged_assume = r#"
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
        assert!(
            verify_alethe_proof(
                forged_assume,
                &["(= x 1)".to_owned(), "(>= x 0)".to_owned()]
            )
            .is_err(),
            "forged assumption content with matching count MUST be rejected!"
        );

        // Forged `all_simplify` claiming `(= false true)` MUST be rejected!
        let forged_simp = r#"
(assume a0 true)
(step t1 (cl (= true false)) :rule all_simplify)
(step t2 (cl (not true) false) :rule equiv1 :premises (t1))
(step t3 (cl false) :rule resolution :premises (t2 a0))
(step t4 (cl (not false)) :rule false)
(step t5 (cl) :rule resolution :premises (t3 t4))
"#;
        assert!(
            verify_alethe_proof(forged_simp, &["true".to_owned()]).is_err(),
            "forged all_simplify `(= true false)` MUST be rejected!"
        );

        // Forged `la_generic` with non-contradictory inequalities MUST be rejected!
        let forged_la = r#"
(assume a0 (< x 5))
(assume a1 (>= x 3))
(step t1 (cl (not (< x 5)) (not (>= x 3))) :rule la_generic :args (1 1))
(step t2 (cl) :rule resolution :premises (t1 a0 a1))
"#;
        assert!(
            verify_alethe_proof(forged_la, &["(< x 5)".to_owned(), "(>= x 3)".to_owned()]).is_err(),
            "non-contradictory la_generic MUST be rejected!"
        );

        // Valid `la_generic` (`x < 5` and `x >= 5` contradict!) MUST pass!
        let valid_la = r#"
(assume a0 (< x 5))
(assume a1 (>= x 5))
(step t1 (cl (not (< x 5)) (not (>= x 5))) :rule la_generic :args (1 1))
(step t2 (cl) :rule resolution :premises (t1 a0 a1))
"#;
        assert!(
            verify_alethe_proof(valid_la, &["(< x 5)".to_owned(), "(>= x 5)".to_owned()]).is_ok(),
            "valid la_generic Farkas contradiction must pass!"
        );

        // Valid integer tightening `x < 0 => x <= -1` MUST pass; false `x < 1 => x <= -1` MUST fail!
        let valid_int_tight = r#"
(assume a0 (< x 0))
(assume a1 (not (<= x (- 1))))
(step t1 (cl (not (< x 0)) (<= x (- 1))) :rule la_generic :args (1 1))
(step t2 (cl) :rule resolution :premises (t1 a0 a1))
"#;
        assert!(
            verify_alethe_proof(
                valid_int_tight,
                &["(< x 0)".to_owned(), "(not (<= x (- 1)))".to_owned()]
            )
            .is_ok(),
            "valid integer tightening `x < 0 => x <= -1` must pass!"
        );
        let invalid_int_tight = r#"
(assume a0 (< x 1))
(assume a1 (not (<= x (- 1))))
(step t1 (cl (not (< x 1)) (<= x (- 1))) :rule la_generic :args (1 1))
(step t2 (cl) :rule resolution :premises (t1 a0 a1))
"#;
        assert!(
            verify_alethe_proof(
                invalid_int_tight,
                &["(< x 1)".to_owned(), "(not (<= x (- 1)))".to_owned()]
            )
            .is_err(),
            "false integer tightening `x < 1 => x <= -1` (SAT at x=0) MUST be rejected!"
        );

        // Non-equality `refl` (`(cl false) :rule refl`) MUST be rejected!
        let bad_refl = r#"
(step t1 (cl false) :rule refl)
(step t2 (cl (not false)) :rule false)
(step t3 (cl) :rule resolution :premises (t1 t2))
"#;
        assert!(verify_alethe_proof(bad_refl, &[]).is_err());

        // `hole` and `trust` MUST be rejected!
        let hole = "(assume a0 (= x 1))\n(step t1 (cl) :rule hole :premises (a0))\n";
        assert!(verify_alethe_proof(hole, &["(= x 1)".to_owned()]).is_err());
        let hole_eq = "(assume a0 (= x 1))\n(step t1 (cl (= x y)) :rule hole)\n";
        assert!(verify_alethe_proof(hole_eq, &["(= x 1)".to_owned()]).is_err());
        let trust = "(assume a0 (= x 1))\n(step t1 (cl) :rule trust :premises (a0))\n";
        assert!(verify_alethe_proof(trust, &["(= x 1)".to_owned()]).is_err());

        // Missing/undefined premise step ID MUST be rejected!
        let missing_prem = r#"
(assume a0 (= x 1))
(step t1 (cl) :rule resolution :premises (a0 missing_step))
"#;
        assert!(verify_alethe_proof(missing_prem, &["(= x 1)".to_owned()]).is_err());

        // Unknown rule MUST be rejected!
        let unknown_rule = r#"
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(step t1 (cl) :rule invented_magic_rule :premises (a0 a1))
"#;
        assert!(
            verify_alethe_proof(
                unknown_rule,
                &["(= x 1)".to_owned(), "(not (= x 1))".to_owned()]
            )
            .is_err()
        );

        // Unclosed anchor MUST be rejected!
        let unclosed_anchor = r#"
(assume a0 (= x 1))
(anchor :step t2)
(assume h0 (= y 2))
(step t1 (cl (= y 2)) :rule refl)
"#;
        assert!(verify_alethe_proof(unclosed_anchor, &["(= x 1)".to_owned()]).is_err());

        // Non-empty final clause (missing top-level `(cl)`) MUST be rejected!
        let no_empty_clause = r#"
(assume a0 (= x 1))
(step t1 (cl (= x x)) :rule refl)
"#;
        assert!(verify_alethe_proof(no_empty_clause, &["(= x 1)".to_owned()]).is_err());

        // Rational strict inequality sign preservation: `(< (/ 1 2) x)` MUST NOT equal `(not (>= (- x (/ 1 2)) 0))`!
        let flipped_rat_lt = r#"
(assume a0 true)
(step t1 (cl (= (< (/ 1 2) x) (not (>= (- x (/ 1 2)) 0)))) :rule all_simplify)
(step t2 (cl) :rule resolution :premises (t1 a0))
"#;
        assert!(verify_alethe_proof(flipped_rat_lt, &["true".to_owned()]).is_err());
    }

    #[test]
    fn f6_hardened_alethe_rejects_real_tightening_named_leak_and_unused_goal() {
        // 1. Real sort tightening MUST be rejected (x = -0.5 satisfies both `x < 0` and `!(x <= -1)`),
        //    whereas Int sort tightening MUST succeed!
        let int_tight_proof = r#"
(assume a0 (< x 0))
(assume a1 (not (<= x (- 1))))
(step t1 (cl (not (< x 0)) (<= x (- 1))) :rule la_generic :args (1 1))
(step t2 (cl) :rule resolution :premises (t1 a0 a1))
"#;
        let asserts = vec!["(< x 0)".to_owned(), "(not (<= x (- 1)))".to_owned()];
        assert!(
            verify_alethe_proof_checked(
                int_tight_proof,
                &asserts,
                &["(declare-const x Int)".to_owned()],
                "QF_LIA",
                Some("(not (<= x (- 1)))"),
                false,
            )
            .is_ok(),
            "Int variable tightening must succeed"
        );
        assert!(
            verify_alethe_proof_checked(
                int_tight_proof,
                &asserts,
                &["(declare-const x Real)".to_owned()],
                "QF_LRA",
                Some("(not (<= x (- 1)))"),
                false,
            )
            .is_err(),
            "Real variable tightening in la_generic MUST be rejected!"
        );
        // Also reject integer tightening in `all_simplify` when variable is `Real`!
        let real_simp_tight = r#"
(assume a0 (< x 0))
(assume a1 (not (<= x (- 1))))
(step t1 (cl (= (< x 0) (<= x (- 1)))) :rule all_simplify)
(step t2 (cl (not (< x 0)) (<= x (- 1))) :rule equiv1 :premises (t1))
(step t3 (cl) :rule resolution :premises (t2 a0 a1))
"#;
        assert!(
            verify_alethe_proof_checked(
                real_simp_tight,
                &asserts,
                &["(declare-const x Real)".to_owned()],
                "ALL",
                Some("(not (<= x (- 1)))"),
                false,
            )
            .is_err(),
            "Real variable tightening in all_simplify MUST be rejected!"
        );

        // 2. Scoped `:named` aliases inside `anchor` MUST NOT leak into or overwrite outer scope!
        let leaked_named_proof = r#"
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(anchor :step t_sub)
(assume h0 (! (= x 1) :named @inner_only))
(step t_sub.1 (cl (= x 1)) :rule refl)
(step t_sub (cl (not (= x 1)) (= x 1)) :rule subproof :discharge (h0))
(step t_bad (cl (= @inner_only (= x 1))) :rule refl)
(step t_end (cl) :rule resolution :premises (a0 a1))
"#;
        assert!(
            verify_alethe_proof_checked(
                leaked_named_proof,
                &["(= x 1)".to_owned(), "(not (= x 1))".to_owned()],
                &["(declare-const x Int)".to_owned()],
                "QF_LIA",
                Some("(not (= x 1))"),
                false,
            )
            .is_err(),
            "inner `:named @inner_only` MUST NOT leak past `subproof` exit!"
        );

        // Conflicting redefinition of an outer `:named` alias inside `anchor` MUST be rejected!
        let overwrite_named_proof = r#"
(assume a0 (! (= x 1) :named @outer))
(assume a1 (not (= x 1)))
(anchor :step t_sub)
(assume h0 (! (= x 2) :named @outer))
(step t_sub.1 (cl (= x 2)) :rule refl)
(step t_sub (cl (not (= x 2)) (= x 2)) :rule subproof :discharge (h0))
(step t_end (cl) :rule resolution :premises (a0 a1))
"#;
        assert!(
            verify_alethe_proof_checked(
                overwrite_named_proof,
                &["(= x 1)".to_owned(), "(not (= x 1))".to_owned()],
                &["(declare-const x Int)".to_owned()],
                "QF_LIA",
                Some("(not (= x 1))"),
                false,
            )
            .is_err(),
            "conflicting `:named` alias redefinition MUST be rejected!"
        );

        // 3. Negated goal dependency check: deriving `(cl)` purely from contradictory hypotheses
        //    WITHOUT using `(not conclusion)` MUST be rejected when `allow_vacuous == false`,
        //    and accepted ONLY when `allow_vacuous == true`!
        let vacuous_proof = r#"
(assume a0 (= x 1))
(assume a1 (not (= x 1)))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
        let vac_asserts = vec![
            "(= x 1)".to_owned(),
            "(not (= x 1))".to_owned(),
            "(not (= y 99))".to_owned(),
        ];
        assert!(
            verify_alethe_proof_checked(
                vacuous_proof,
                &vac_asserts,
                &[
                    "(declare-const x Int)".to_owned(),
                    "(declare-const y Int)".to_owned()
                ],
                "QF_LIA",
                Some("(not (= y 99))"),
                false,
            )
            .is_err(),
            "proof ignoring negated conclusion MUST be rejected when allow_vacuous == false!"
        );
        assert!(
            verify_alethe_proof_checked(
                vacuous_proof,
                &vac_asserts,
                &[
                    "(declare-const x Int)".to_owned(),
                    "(declare-const y Int)".to_owned()
                ],
                "QF_LIA",
                Some("(not (= y 99))"),
                true,
            )
            .is_ok(),
            "explicitly allow_vacuous == true permits hypothesis-only refutation"
        );
    }
}
