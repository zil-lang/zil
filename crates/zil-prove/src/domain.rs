//! Pre-simplification Domain of Definition `D(e)` for ZIL formal expressions.
//!
//! Soundness invariant (Appendix §3.3):
//! - `D(e)` MUST be computed over the UNSIMPLIFIED [`LogicExpr`] BEFORE any
//!   algebraic rewriting or tautology folding (so `x / 0 == x / 0` yields
//!   `D = (0 != 0) = false`, `x % 0 == x` yields `D = (0 != 0) = false`, and
//!   `false ==> x / 0 == 1` yields `D = (false ==> (0 != 0)) = true`).
//! - Short-circuit connectives (`&&`, `||`, `==>`, `if-then-else`) guard the
//!   domain of their dependent subexpressions.
//! - Both `forall x: T, P` and `exists x: T, P` require `forall x: T, D(P)`
//!   so an existential witness can NEVER hide undefinedness on another input.
//! - `old(e)` switches domain evaluation to the entry state (`old(D_entry(e))`)
//!   while preserving lexically bound quantifiers and logic variables.
//! - Preconditions `requires P_1, ..., P_n` generate left-to-right domain
//!   obligations: `D(P_k)` MUST be proved under entry type invariants and
//!   `P_1 ∧ ... ∧ P_{k-1}` BEFORE `P_k` may be assumed.

use crate::expr::{IntWidth, LogicExpr, LogicTy, resolve_formal_ty};
use std::collections::BTreeMap;
use zil_syntax::formal::{FormalBinOp, FormalInt, FormalQuant, FormalUnOp, ModelFnDecl};

/// Environment for computing `D(e)` over a [`LogicExpr`].
#[derive(Clone, Debug)]
pub struct DomainEnv {
    /// Target pointer width (`32` or `64`) for `usize`/`isize` bounds and shift widths.
    pub pointer_width: u32,
    /// Optional domain predicates for named models/functions:
    /// `callee -> (formal_param_symbols, domain_predicate)`.
    pub callee_domains: BTreeMap<String, (Vec<String>, LogicExpr)>,
    /// True while traversing under `old(...)` (entry state).
    pub in_entry_state: bool,
}

impl Default for DomainEnv {
    fn default() -> Self {
        Self {
            pointer_width: 64,
            callee_domains: BTreeMap::new(),
            in_entry_state: false,
        }
    }
}

fn callee_short_name(name: &str) -> &str {
    let after_dot = name.rsplit('.').next().unwrap_or(name);
    after_dot.rsplit("::").next().unwrap_or(after_dot)
}

impl DomainEnv {
    pub fn with_pointer_width(pointer_width: u32) -> Self {
        Self {
            pointer_width: crate::reuse::normalize_pointer_width(pointer_width),
            ..Self::default()
        }
    }

    pub fn register_callee_domain(
        &mut self,
        callee: impl Into<String>,
        params: Vec<String>,
        domain: LogicExpr,
    ) {
        self.callee_domains.insert(callee.into(), (params, domain));
    }

    /// Looks up a callee's domain predicate by exact name first, falling back to an
    /// unambiguous short name (after the last `.` or `::`) when exact lookup misses.
    pub fn lookup_callee_domain(&self, callee: &str) -> Option<&(Vec<String>, LogicExpr)> {
        if let Some(exact) = self.callee_domains.get(callee) {
            return Some(exact);
        }
        let target_short = callee_short_name(callee);
        let mut found: Option<&(Vec<String>, LogicExpr)> = None;
        for (k, v) in &self.callee_domains {
            if callee_short_name(k) == target_short {
                if found.is_some() {
                    // Ambiguous short name: fail closed (do not guess).
                    return None;
                }
                found = Some(v);
            }
        }
        found
    }

    pub fn has_callee_domain(&self, callee: &str) -> bool {
        self.lookup_callee_domain(callee).is_some()
    }

    pub fn is_empty_callee_domains(&self) -> bool {
        self.callee_domains.is_empty()
    }
}

/// Returns `true` iff `expr` is structurally the literal boolean `true`.
pub fn is_trivially_true(expr: &LogicExpr) -> bool {
    matches!(expr, LogicExpr::Bool(true))
}

/// Maps a finite machine integer surface type name (`u8`..`i64`, `usize`, `isize`) to its
/// [`IntWidth`]. Returns `None` for unbounded mathematical `Int` and all non-machine-integer types.
pub fn int_width_from_type_name(ty_name: &str) -> Option<IntWidth> {
    let mut t = ty_name.trim();
    while t.ends_with('^') || t.ends_with('~') {
        t = t[..t.len() - 1].trim();
    }
    if let Some((base, _)) = t.split_once('@') {
        t = base.trim();
    }
    match t {
        "u8" => Some(IntWidth::U8),
        "i8" => Some(IntWidth::I8),
        "u16" => Some(IntWidth::U16),
        "i16" => Some(IntWidth::I16),
        "u32" => Some(IntWidth::U32),
        "i32" => Some(IntWidth::I32),
        "u64" => Some(IntWidth::U64),
        "i64" => Some(IntWidth::I64),
        "usize" => Some(IntWidth::Usize),
        "isize" => Some(IntWidth::Isize),
        _ => None,
    }
}

fn mk_not(e: LogicExpr) -> LogicExpr {
    LogicExpr::Unary {
        op: FormalUnOp::Not,
        expr: Box::new(e),
        ty: LogicTy::Bool,
    }
}

fn mk_and(a: LogicExpr, b: LogicExpr) -> LogicExpr {
    if is_trivially_true(&a) {
        return b;
    }
    if is_trivially_true(&b) {
        return a;
    }
    LogicExpr::Binary {
        op: FormalBinOp::And,
        lhs: Box::new(a),
        rhs: Box::new(b),
        ty: LogicTy::Bool,
    }
}

/// Conjoins two domain predicates, simplifying trivial `true` operands.
pub fn conjoin_domain(a: LogicExpr, b: LogicExpr) -> LogicExpr {
    mk_and(a, b)
}

fn mk_and_all(items: impl IntoIterator<Item = LogicExpr>) -> LogicExpr {
    let mut acc = LogicExpr::Bool(true);
    for item in items {
        acc = mk_and(acc, item);
    }
    acc
}

fn mk_implies(a: LogicExpr, b: LogicExpr) -> LogicExpr {
    if is_trivially_true(&b) {
        return LogicExpr::Bool(true);
    }
    if is_trivially_true(&a) {
        return b;
    }
    LogicExpr::Binary {
        op: FormalBinOp::Implies,
        lhs: Box::new(a),
        rhs: Box::new(b),
        ty: LogicTy::Bool,
    }
}

fn mk_cmp(op: FormalBinOp, lhs: LogicExpr, rhs: LogicExpr) -> LogicExpr {
    LogicExpr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        ty: LogicTy::Bool,
    }
}

fn len_expr_for_seq_like(base: &LogicExpr) -> LogicExpr {
    match base.ty() {
        LogicTy::Array { len, .. } => LogicExpr::Int(FormalInt::from_u64(len)),
        _ => LogicExpr::SeqLen(Box::new(base.clone())),
    }
}

fn in_range_expr(val: &LogicExpr, width: IntWidth, pointer_width: u32) -> LogicExpr {
    let Some((lo, hi)) = width.bounds(pointer_width) else {
        return LogicExpr::Bool(true);
    };
    mk_and(
        mk_cmp(FormalBinOp::Le, LogicExpr::Int(lo), val.clone()),
        mk_cmp(FormalBinOp::Le, val.clone(), LogicExpr::Int(hi)),
    )
}

/// Builds the parameter integer-range domain predicate
/// `⋀_{i: machine int} (lo(T_i) <= p_i && p_i <= hi(T_i))` for `(param_name, param_ty)` pairs.
/// Unbounded `Int` and non-machine-integer parameters impose no range bound.
pub fn param_range_domain(params: &[(String, String)], pointer_width: u32) -> LogicExpr {
    let pw = crate::reuse::normalize_pointer_width(pointer_width);
    let mut acc = LogicExpr::Bool(true);
    for (pname, pty) in params {
        if let Some(w) = int_width_from_type_name(pty) {
            let var = LogicExpr::Term {
                smt: pname.clone(),
                ty: LogicTy::Int(w),
            };
            acc = mk_and(acc, in_range_expr(&var, w, pw));
        }
    }
    acc
}

/// Builds a [`DomainEnv`] registering for EVERY `#model fn` BOTH its finite machine-integer
/// parameter-range constraints AND its body's pre-simplification `D(body)`.
pub fn domain_env_for_models(models: &[ModelFnDecl], pointer_width: u32) -> DomainEnv {
    let pw = crate::reuse::normalize_pointer_width(pointer_width);
    let mut env = DomainEnv::with_pointer_width(pw);

    // Pass 1: register declared machine-integer parameter ranges for every model.
    for m in models {
        let param_names: Vec<String> = m.params.iter().map(|(n, _)| n.clone()).collect();
        let pdom = param_range_domain(&m.params, pw);
        if !is_trivially_true(&pdom) {
            env.register_callee_domain(m.name.clone(), param_names, pdom);
        }
    }

    // Pass 2: conjoin pre-simplification `D(body)` for every model with a lowerable body.
    let empty_sym_env = crate::verify::SymEnv {
        pointer_width: pw,
        ..crate::verify::SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    for m in models {
        let Some(body) = &m.body else {
            continue;
        };
        let param_names: Vec<String> = m.params.iter().map(|(n, _)| n.clone()).collect();
        let pdom = param_range_domain(&m.params, pw);
        let mut declared: BTreeMap<String, String> = BTreeMap::new();
        let mut bound_vars: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
        for (pname, pty) in &m.params {
            let lty = resolve_formal_ty(pty, None).unwrap_or(LogicTy::Int(IntWidth::MathInt));
            declared.insert(pname.clone(), lty.smt_sort().to_owned());
            bound_vars.insert(pname.clone(), (pname.clone(), lty));
        }
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &empty_sym_env,
            entry: &empty_sym_env,
            func: None,
            ir: None,
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut declared,
            bound_vars,
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: true,
        };
        if let Ok(body_logic) = ctx.lower_to_logic(body) {
            let d_body = domain_of_definition(&body_logic, &env);
            let full_dom = mk_and(pdom, d_body);
            if !is_trivially_true(&full_dom) {
                env.register_callee_domain(m.name.clone(), param_names, full_dom);
            }
        }
    }

    env
}

fn subst_expr(expr: &LogicExpr, map: &BTreeMap<String, LogicExpr>) -> LogicExpr {
    if map.is_empty() {
        return expr.clone();
    }
    match expr {
        LogicExpr::Bool(_) | LogicExpr::Int(_) | LogicExpr::Str(_) | LogicExpr::EmptySeq => {
            expr.clone()
        }
        LogicExpr::BoundVar { sym, .. } | LogicExpr::Term { smt: sym, .. } => {
            map.get(sym).cloned().unwrap_or_else(|| expr.clone())
        }
        LogicExpr::ListLit(xs) => {
            LogicExpr::ListLit(xs.iter().map(|x| subst_expr(x, map)).collect())
        }
        LogicExpr::Old(inner) => LogicExpr::Old(Box::new(subst_expr(inner, map))),
        LogicExpr::Cast { expr, target_ty } => LogicExpr::Cast {
            expr: Box::new(subst_expr(expr, map)),
            target_ty: target_ty.clone(),
        },
        LogicExpr::FloatIsFinite(e) => LogicExpr::FloatIsFinite(Box::new(subst_expr(e, map))),
        LogicExpr::FloatIsIntegral(e) => LogicExpr::FloatIsIntegral(Box::new(subst_expr(e, map))),
        LogicExpr::Unary { op, expr, ty } => LogicExpr::Unary {
            op: *op,
            expr: Box::new(subst_expr(expr, map)),
            ty: ty.clone(),
        },
        LogicExpr::Binary { op, lhs, rhs, ty } => LogicExpr::Binary {
            op: *op,
            lhs: Box::new(subst_expr(lhs, map)),
            rhs: Box::new(subst_expr(rhs, map)),
            ty: ty.clone(),
        },
        LogicExpr::If {
            cond,
            then_br,
            else_br,
            ty,
        } => LogicExpr::If {
            cond: Box::new(subst_expr(cond, map)),
            then_br: Box::new(subst_expr(then_br, map)),
            else_br: Box::new(subst_expr(else_br, map)),
            ty: ty.clone(),
        },
        LogicExpr::Quant {
            kind,
            var_sym,
            var_ty,
            body,
        } => {
            if map.contains_key(var_sym) {
                let mut inner_map = map.clone();
                inner_map.remove(var_sym);
                LogicExpr::Quant {
                    kind: *kind,
                    var_sym: var_sym.clone(),
                    var_ty: var_ty.clone(),
                    body: Box::new(subst_expr(body, &inner_map)),
                }
            } else {
                LogicExpr::Quant {
                    kind: *kind,
                    var_sym: var_sym.clone(),
                    var_ty: var_ty.clone(),
                    body: Box::new(subst_expr(body, map)),
                }
            }
        }
        LogicExpr::SeqLen(e) => LogicExpr::SeqLen(Box::new(subst_expr(e, map))),
        LogicExpr::SeqPrefixOf(a, b) => {
            LogicExpr::SeqPrefixOf(Box::new(subst_expr(a, map)), Box::new(subst_expr(b, map)))
        }
        LogicExpr::SeqIndex(b, i) => {
            LogicExpr::SeqIndex(Box::new(subst_expr(b, map)), Box::new(subst_expr(i, map)))
        }
        LogicExpr::SeqSlice { base, start, end } => LogicExpr::SeqSlice {
            base: Box::new(subst_expr(base, map)),
            start: Box::new(subst_expr(start, map)),
            end: end.as_ref().map(|e| Box::new(subst_expr(e, map))),
        },
        LogicExpr::Call { callee, args, ty } => LogicExpr::Call {
            callee: callee.clone(),
            args: args.iter().map(|a| subst_expr(a, map)).collect(),
            ty: ty.clone(),
        },
        LogicExpr::InlinedCall { args, guard, value } => LogicExpr::InlinedCall {
            args: args.iter().map(|a| subst_expr(a, map)).collect(),
            guard: Box::new(subst_expr(guard, map)),
            value: Box::new(subst_expr(value, map)),
        },
    }
}

/// Computes the exact pre-simplification Domain of Definition `D(expr)` according to
/// Appendix §3.3.
pub fn domain_of_definition(expr: &LogicExpr, env: &DomainEnv) -> LogicExpr {
    match expr {
        // Constants and available bindings are always defined.
        LogicExpr::Bool(_)
        | LogicExpr::Int(_)
        | LogicExpr::Str(_)
        | LogicExpr::EmptySeq
        | LogicExpr::BoundVar { .. }
        | LogicExpr::Term { .. } => LogicExpr::Bool(true),

        LogicExpr::ListLit(xs) => mk_and_all(xs.iter().map(|x| domain_of_definition(x, env))),

        LogicExpr::FloatIsFinite(inner) | LogicExpr::FloatIsIntegral(inner) => {
            domain_of_definition(inner, env)
        }

        LogicExpr::Unary { expr, .. } => domain_of_definition(expr, env),

        LogicExpr::Binary { op, lhs, rhs, .. } => match op {
            // Short-circuit conjunction & implication: `D(a) ∧ (a ==> D(b))`.
            FormalBinOp::And | FormalBinOp::Implies => {
                let da = domain_of_definition(lhs, env);
                let db = domain_of_definition(rhs, env);
                mk_and(da, mk_implies((**lhs).clone(), db))
            }
            // Short-circuit disjunction: `D(a) ∧ (!a ==> D(b))`.
            FormalBinOp::Or => {
                let da = domain_of_definition(lhs, env);
                let db = domain_of_definition(rhs, env);
                mk_and(da, mk_implies(mk_not((**lhs).clone()), db))
            }
            // Integer division and remainder require `b != 0`; IEEE float division has no int div0 trap.
            FormalBinOp::Div | FormalBinOp::Mod => {
                let da = domain_of_definition(lhs, env);
                let db = domain_of_definition(rhs, env);
                if matches!(lhs.ty(), LogicTy::Float(_)) || matches!(rhs.ty(), LogicTy::Float(_)) {
                    mk_and(da, db)
                } else {
                    let nonzero = mk_cmp(
                        FormalBinOp::Ne,
                        (**rhs).clone(),
                        LogicExpr::Int(FormalInt::zero()),
                    );
                    mk_and_all([da, db, nonzero])
                }
            }
            // Shifts `<<` and `>>` on machine width `N` require `0 <= b && b < N`.
            FormalBinOp::Shl | FormalBinOp::Shr => {
                let da = domain_of_definition(lhs, env);
                let db = domain_of_definition(rhs, env);
                let width_bits = match lhs.ty() {
                    LogicTy::Int(w) => w.bit_width(env.pointer_width),
                    _ => None,
                };
                if let Some(bits) = width_bits {
                    let ge0 = mk_cmp(
                        FormalBinOp::Le,
                        LogicExpr::Int(FormalInt::zero()),
                        (**rhs).clone(),
                    );
                    let lt_n = mk_cmp(
                        FormalBinOp::Lt,
                        (**rhs).clone(),
                        LogicExpr::Int(FormalInt::from_u64(u64::from(bits))),
                    );
                    mk_and_all([da, db, ge0, lt_n])
                } else {
                    // Without a concrete machine width, shift is undefined.
                    LogicExpr::Bool(false)
                }
            }
            // Strict comparisons, equality, iff, arithmetic, wrapping, bitwise, concat: `D(a) ∧ D(b)`.
            FormalBinOp::Add
            | FormalBinOp::Sub
            | FormalBinOp::Mul
            | FormalBinOp::WrappingAdd
            | FormalBinOp::WrappingSub
            | FormalBinOp::WrappingMul
            | FormalBinOp::BitAnd
            | FormalBinOp::BitOr
            | FormalBinOp::BitXor
            | FormalBinOp::Concat
            | FormalBinOp::Eq
            | FormalBinOp::Ne
            | FormalBinOp::Lt
            | FormalBinOp::Le
            | FormalBinOp::Gt
            | FormalBinOp::Ge
            | FormalBinOp::Iff => {
                let da = domain_of_definition(lhs, env);
                let db = domain_of_definition(rhs, env);
                mk_and(da, db)
            }
        },

        // Conditional: `D(c) ∧ (c ==> D(t)) ∧ (!c ==> D(f))`.
        LogicExpr::If {
            cond,
            then_br,
            else_br,
            ..
        } => {
            let dc = domain_of_definition(cond, env);
            let dt = domain_of_definition(then_br, env);
            let df = domain_of_definition(else_br, env);
            mk_and_all([
                dc,
                mk_implies((**cond).clone(), dt),
                mk_implies(mk_not((**cond).clone()), df),
            ])
        }

        // Sequence / Array / Slice indexing: `D(xs) ∧ D(i) ∧ 0 <= i && i < len(xs)`.
        LogicExpr::SeqIndex(base, idx) => {
            let db = domain_of_definition(base, env);
            let di = domain_of_definition(idx, env);
            let ge0 = mk_cmp(
                FormalBinOp::Le,
                LogicExpr::Int(FormalInt::zero()),
                (**idx).clone(),
            );
            let lt_len = mk_cmp(
                FormalBinOp::Lt,
                (**idx).clone(),
                len_expr_for_seq_like(base),
            );
            mk_and_all([db, di, ge0, lt_len])
        }

        // Slicing `xs[a..b]` or `xs[a..]`: `D(xs) ∧ D(a) ∧ D(b) ∧ 0 <= a <= b <= len(xs)`.
        LogicExpr::SeqSlice { base, start, end } => {
            let db = domain_of_definition(base, env);
            let ds = domain_of_definition(start, env);
            let len = len_expr_for_seq_like(base);
            let ge0 = mk_cmp(
                FormalBinOp::Le,
                LogicExpr::Int(FormalInt::zero()),
                (**start).clone(),
            );
            match end {
                Some(e) => {
                    let de = domain_of_definition(e, env);
                    let a_le_b = mk_cmp(FormalBinOp::Le, (**start).clone(), (**e).clone());
                    let b_le_len = mk_cmp(FormalBinOp::Le, (**e).clone(), len);
                    mk_and_all([db, ds, de, ge0, a_le_b, b_le_len])
                }
                None => {
                    let a_le_len = mk_cmp(FormalBinOp::Le, (**start).clone(), len);
                    mk_and_all([db, ds, ge0, a_le_len])
                }
            }
        }

        LogicExpr::SeqLen(e) => domain_of_definition(e, env),

        LogicExpr::SeqPrefixOf(a, b) => {
            mk_and(domain_of_definition(a, env), domain_of_definition(b, env))
        }

        // Checked machine cast `cast(e, T)`:
        // - int -> machine int T: `D(e) ∧ in_range(e, T)`
        // - float -> machine int T: `D(e) ∧ is_finite(e) ∧ is_integral(e) ∧ in_range(e, T)`
        LogicExpr::Cast { expr, target_ty } => {
            let d_inner = domain_of_definition(expr, env);
            match target_ty {
                LogicTy::Int(w) if w.is_machine() => {
                    let range = in_range_expr(expr, *w, env.pointer_width);
                    if matches!(expr.ty(), LogicTy::Float(_)) {
                        let finite = LogicExpr::FloatIsFinite(expr.clone());
                        let integral = LogicExpr::FloatIsIntegral(expr.clone());
                        mk_and_all([d_inner, finite, integral, range])
                    } else {
                        mk_and(d_inner, range)
                    }
                }
                _ => d_inner,
            }
        }

        // Model / function calls: `D(args) ∧ callee_domain(args)`.
        LogicExpr::Call { callee, args, .. } => {
            let d_args = mk_and_all(args.iter().map(|a| domain_of_definition(a, env)));
            if let Some((param_syms, dom_pred)) = env.lookup_callee_domain(callee) {
                if param_syms.len() != args.len() {
                    return LogicExpr::Bool(false);
                }
                let mut subst = BTreeMap::new();
                for (psym, arg) in param_syms.iter().zip(args.iter()) {
                    subst.insert(psym.clone(), arg.clone());
                }
                let instantiated = subst_expr(dom_pred, &subst);
                mk_and(d_args, instantiated)
            } else {
                d_args
            }
        }

        // Inlined pure program function/method or `#model` call:
        // `D(args) ∧ guard ∧ D(value)` so argument undefinedness, parameter ranges,
        // callee trap/assert guards, and unfolded model body domains are NEVER dropped
        // while still respecting outer short-circuit connectives (`&&`, `||`, `==>`, `if`).
        LogicExpr::InlinedCall { args, guard, value } => {
            let d_args = mk_and_all(args.iter().map(|a| domain_of_definition(a, env)));
            let d_val = domain_of_definition(value, env);
            mk_and_all([d_args, (**guard).clone(), d_val])
        }

        // Quantifiers: BOTH `forall` AND `exists` require `forall x: T, D(body)`!
        // An existential witness MUST NEVER hide undefinedness on another input.
        LogicExpr::Quant {
            var_sym,
            var_ty,
            body,
            ..
        } => {
            let d_body = domain_of_definition(body, env);
            if is_trivially_true(&d_body) {
                LogicExpr::Bool(true)
            } else {
                LogicExpr::Quant {
                    kind: FormalQuant::Forall,
                    var_sym: var_sym.clone(),
                    var_ty: var_ty.clone(),
                    body: Box::new(d_body),
                }
            }
        }

        // `old(e)` switches domain evaluation to the entry state under the outer guard.
        LogicExpr::Old(inner) => {
            let mut entry_env = env.clone();
            entry_env.in_entry_state = true;
            let d_inner = domain_of_definition(inner, &entry_env);
            if is_trivially_true(&d_inner) {
                LogicExpr::Bool(true)
            } else {
                LogicExpr::Old(Box::new(d_inner))
            }
        }
    }
}

/// Computes left-to-right domain obligations for a list of preconditions
/// `requires P_1, ..., P_n`.
///
/// For each index `k`, returns `(prior_assumptions = [P_1, ..., P_{k-1}], D(P_k))`
/// so callers MUST discharge `entry_type_invariants ∧ P_1 ∧ ... ∧ P_{k-1} ==> D(P_k)`
/// BEFORE assuming `P_k`.
pub fn requires_domain_obligations(
    requires: &[LogicExpr],
    env: &DomainEnv,
) -> Vec<(Vec<LogicExpr>, LogicExpr)> {
    let mut out = Vec::with_capacity(requires.len());
    let mut assumed: Vec<LogicExpr> = Vec::with_capacity(requires.len());
    for req in requires {
        let dom = domain_of_definition(req, env);
        out.push((assumed.clone(), dom));
        assumed.push(req.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::FloatWidth;
    use crate::smt::{SmtSolver, SmtVc, check_vc};

    fn term(name: &str, ty: LogicTy) -> LogicExpr {
        LogicExpr::Term {
            smt: name.to_owned(),
            ty,
        }
    }

    fn int(v: i64) -> LogicExpr {
        LogicExpr::Int(FormalInt::from_i64(v))
    }

    fn bin(op: FormalBinOp, lhs: LogicExpr, rhs: LogicExpr, ty: LogicTy) -> LogicExpr {
        LogicExpr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
            ty,
        }
    }

    fn check_smt_valid(name: &str, decls: &[&str], hyps: &[&str], expr: &LogicExpr) -> bool {
        let vc = SmtVc {
            name: name.to_owned(),
            logic: "ALL".to_owned(),
            declarations: decls.iter().map(|s| (*s).to_owned()).collect(),
            hypotheses: hyps.iter().map(|s| (*s).to_owned()).collect(),
            conclusion: expr.emit_smt(),
            allow_vacuous: false,
        };
        check_vc(&vc, SmtSolver::Z3, false).is_proved(false)
    }

    #[test]
    fn domain_pre_simplification_catches_div0_and_mod0_and_guards_implication() {
        let env = DomainEnv::default();
        let x = term("x", LogicTy::Int(IntWidth::I64));

        // 1. `x % 0 == x`: D MUST be `(0 != 0)` -> FALSE (refuted!).
        let mod0_eq = bin(
            FormalBinOp::Eq,
            bin(
                FormalBinOp::Mod,
                x.clone(),
                int(0),
                LogicTy::Int(IntWidth::MathInt),
            ),
            x.clone(),
            LogicTy::Bool,
        );
        let d_mod0 = domain_of_definition(&mod0_eq, &env);
        assert!(
            !check_smt_valid("d_mod0", &["(declare-const x Int)"], &["true"], &d_mod0),
            "D(x % 0 == x) MUST fail: {}",
            d_mod0.emit_smt()
        );

        // 2. `x / 0 == x / 0`: D MUST be `(0 != 0) && (0 != 0)` -> FALSE (NO reflexivity simplification!).
        let div0 = bin(
            FormalBinOp::Div,
            x.clone(),
            int(0),
            LogicTy::Int(IntWidth::MathInt),
        );
        let div0_refl = bin(FormalBinOp::Eq, div0.clone(), div0, LogicTy::Bool);
        let d_div0_refl = domain_of_definition(&div0_refl, &env);
        assert!(
            !check_smt_valid(
                "d_div0_refl",
                &["(declare-const x Int)"],
                &["true"],
                &d_div0_refl
            ),
            "D(x / 0 == x / 0) MUST fail before simplification: {}",
            d_div0_refl.emit_smt()
        );

        // 3. `false ==> x / 0 == 1`: D MUST be `(false ==> (0 != 0))` -> TRUE (short-circuit)!
        let guarded = bin(
            FormalBinOp::Implies,
            LogicExpr::Bool(false),
            bin(
                FormalBinOp::Eq,
                bin(
                    FormalBinOp::Div,
                    x.clone(),
                    int(0),
                    LogicTy::Int(IntWidth::MathInt),
                ),
                int(1),
                LogicTy::Bool,
            ),
            LogicTy::Bool,
        );
        let d_guarded = domain_of_definition(&guarded, &env);
        assert!(
            check_smt_valid(
                "d_false_implies_div0",
                &["(declare-const x Int)"],
                &["true"],
                &d_guarded
            ),
            "D(false ==> x / 0 == 1) MUST be valid: {}",
            d_guarded.emit_smt()
        );

        // 4. IEEE float division by zero has NO integer div-by-zero trap.
        let fx = term("fx", LogicTy::Float(FloatWidth::F64));
        let fy = term("fy", LogicTy::Float(FloatWidth::F64));
        let fdiv = bin(FormalBinOp::Div, fx, fy, LogicTy::Float(FloatWidth::F64));
        assert!(is_trivially_true(&domain_of_definition(&fdiv, &env)));
    }

    #[test]
    fn domain_exists_requires_forall_over_domain() {
        let env = DomainEnv::default();
        let xs = term("xs", LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::I64))));
        let qv = LogicExpr::BoundVar {
            sym: "qv0".to_owned(),
            ty: LogicTy::Int(IntWidth::U8),
        };
        // `exists i: u8, xs[i] == 0` -> D MUST be `forall i: u8, 0 <= i && i < len(xs)`!
        let exists_expr = LogicExpr::Quant {
            kind: FormalQuant::Exists,
            var_sym: "qv0".to_owned(),
            var_ty: LogicTy::Int(IntWidth::U8),
            body: Box::new(bin(
                FormalBinOp::Eq,
                LogicExpr::SeqIndex(Box::new(xs), Box::new(qv)),
                int(0),
                LogicTy::Bool,
            )),
        };
        let d_exists = domain_of_definition(&exists_expr, &env);
        assert!(
            matches!(
                d_exists,
                LogicExpr::Quant {
                    kind: FormalQuant::Forall,
                    ..
                }
            ),
            "D(exists ...) MUST be universally quantified, got {d_exists:?}"
        );
        // With len(xs) == 10, `exists i: u8, xs[i] == 0` has UNDEFINED domain (i=255 OOB)!
        assert!(
            !check_smt_valid(
                "d_exists_len_10",
                &["(declare-const xs (Seq Int))"],
                &["(= (seq.len xs) 10)"],
                &d_exists
            ),
            "D(exists i: u8, xs[i] == 0) MUST fail when len(xs) == 10"
        );
        // With len(xs) == 256, every u8 index 0..=255 is in bounds -> valid!
        assert!(
            check_smt_valid(
                "d_exists_len_256",
                &["(declare-const xs (Seq Int))"],
                &["(= (seq.len xs) 256)"],
                &d_exists
            ),
            "D(exists i: u8, xs[i] == 0) MUST hold when len(xs) == 256"
        );
    }

    #[test]
    fn domain_old_under_outer_guard_and_left_to_right_requires() {
        let env = DomainEnv::default();
        let res = term("result", LogicTy::Bool);
        let old_xs = term(
            "old_xs",
            LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::I64))),
        );
        let k = term("k", LogicTy::Int(IntWidth::I64));

        // `result ==> old(xs[0]) == k` -> D = `result ==> old(0 <= 0 && 0 < len(xs))`
        let post = bin(
            FormalBinOp::Implies,
            res,
            bin(
                FormalBinOp::Eq,
                LogicExpr::Old(Box::new(LogicExpr::SeqIndex(
                    Box::new(old_xs.clone()),
                    Box::new(int(0)),
                ))),
                k,
                LogicTy::Bool,
            ),
            LogicTy::Bool,
        );
        let d_post = domain_of_definition(&post, &env);
        assert!(
            check_smt_valid(
                "d_old_guarded_ok",
                &[
                    "(declare-const result Bool)",
                    "(declare-const old_xs (Seq Int))"
                ],
                &["(=> result (> (seq.len old_xs) 0))"],
                &d_post
            ),
            "D(result ==> old(xs[0]) == k) must hold when result => len(old_xs) > 0"
        );
        assert!(
            !check_smt_valid(
                "d_old_guarded_bad",
                &[
                    "(declare-const result Bool)",
                    "(declare-const old_xs (Seq Int))"
                ],
                &["result", "(= (seq.len old_xs) 0)"],
                &d_post
            ),
            "D(result ==> old(xs[0]) == k) must fail when result && len(old_xs) == 0"
        );

        // Left-to-right requires: `requires xs.len() > 0; requires xs[0] > 0`
        let p1 = bin(
            FormalBinOp::Gt,
            LogicExpr::SeqLen(Box::new(old_xs.clone())),
            int(0),
            LogicTy::Bool,
        );
        let p2 = bin(
            FormalBinOp::Gt,
            LogicExpr::SeqIndex(Box::new(old_xs), Box::new(int(0))),
            int(0),
            LogicTy::Bool,
        );
        let obs = requires_domain_obligations(&[p1, p2], &env);
        assert_eq!(obs.len(), 2);
        assert!(obs[0].0.is_empty());
        assert!(is_trivially_true(&obs[0].1));
        assert_eq!(obs[1].0.len(), 1);
        assert!(
            check_smt_valid(
                "d_req_ltr",
                &["(declare-const old_xs (Seq Int))"],
                &[&obs[1].0[0].emit_smt()],
                &obs[1].1
            ),
            "second requires D(xs[0] > 0) must be proved from first requires xs.len() > 0"
        );
    }

    #[test]
    fn domain_shifts_slices_and_casts() {
        let env = DomainEnv::with_pointer_width(64);
        let a = term("a", LogicTy::Int(IntWidth::U32));
        let b = term("b", LogicTy::Int(IntWidth::U32));
        let shl = bin(FormalBinOp::Shl, a, b, LogicTy::Int(IntWidth::U32));
        let d_shl = domain_of_definition(&shl, &env);
        assert!(check_smt_valid(
            "d_shl_ok",
            &["(declare-const b Int)"],
            &["(and (<= 0 b) (< b 32))"],
            &d_shl
        ));
        assert!(!check_smt_valid(
            "d_shl_oob",
            &["(declare-const b Int)"],
            &["(= b 32)"],
            &d_shl
        ));

        let x = term("x", LogicTy::Int(IntWidth::I64));
        let cast_u8 = LogicExpr::Cast {
            expr: Box::new(x),
            target_ty: LogicTy::Int(IntWidth::U8),
        };
        let d_cast = domain_of_definition(&cast_u8, &env);
        assert!(check_smt_valid(
            "d_cast_ok",
            &["(declare-const x Int)"],
            &["(and (<= 0 x) (<= x 255))"],
            &d_cast
        ));
        assert!(!check_smt_valid(
            "d_cast_oob",
            &["(declare-const x Int)"],
            &["(= x 256)"],
            &d_cast
        ));
    }

    #[test]
    fn domain_propagates_registered_callee_domains_for_models() {
        let mut env = DomainEnv::with_pointer_width(64);
        let x = term("x", LogicTy::Int(IntWidth::I64));
        let y = term("y", LogicTy::Int(IntWidth::I64));

        // Register model `bad_div0(p)` whose body `p / 0` has domain `0 != 0`.
        let p = term("p", LogicTy::Int(IntWidth::I64));
        let bad_body = bin(FormalBinOp::Div, p, int(0), LogicTy::Int(IntWidth::MathInt));
        let d_bad_body = domain_of_definition(&bad_body, &env);
        env.register_callee_domain("bad_div0", vec!["p".to_owned()], d_bad_body);
        assert!(env.has_callee_domain("bad_div0"));

        let call_bad = LogicExpr::Call {
            callee: "bad_div0".to_owned(),
            args: vec![x.clone()],
            ty: LogicTy::Int(IntWidth::I64),
        };
        let refl_bad = bin(FormalBinOp::Eq, call_bad.clone(), call_bad, LogicTy::Bool);
        let d_refl_bad = domain_of_definition(&refl_bad, &env);
        assert!(
            !check_smt_valid(
                "d_model_bad_div0",
                &["(declare-const x Int)"],
                &["true"],
                &d_refl_bad
            ),
            "D(bad_div0(x) == bad_div0(x)) MUST fail when bad_div0's domain is registered: {}",
            d_refl_bad.emit_smt()
        );

        // Register model `req_nz(a, b)` with domain `b != 0`.
        let b = term("b", LogicTy::Int(IntWidth::I64));
        let d_nz = bin(FormalBinOp::Ne, b, int(0), LogicTy::Bool);
        env.register_callee_domain("req_nz", vec!["a".to_owned(), "b".to_owned()], d_nz);

        let call_zero = LogicExpr::Call {
            callee: "req_nz".to_owned(),
            args: vec![x.clone(), int(0)],
            ty: LogicTy::Int(IntWidth::I64),
        };
        assert!(
            !check_smt_valid(
                "d_model_req_nz_zero",
                &["(declare-const x Int)"],
                &["true"],
                &domain_of_definition(&call_zero, &env)
            ),
            "D(req_nz(x, 0)) MUST fail"
        );

        let call_nonzero = LogicExpr::Call {
            callee: "req_nz".to_owned(),
            args: vec![x, y],
            ty: LogicTy::Int(IntWidth::I64),
        };
        assert!(
            check_smt_valid(
                "d_model_req_nz_ok",
                &["(declare-const x Int)", "(declare-const y Int)"],
                &["(not (= y 0))"],
                &domain_of_definition(&call_nonzero, &env)
            ),
            "D(req_nz(x, y)) MUST hold under y != 0"
        );
    }

    #[test]
    fn domain_env_for_models_enforces_machine_param_ranges_and_short_name_fallback() {
        assert_eq!(int_width_from_type_name("u8"), Some(IntWidth::U8));
        assert_eq!(int_width_from_type_name("i64^"), Some(IntWidth::I64));
        assert_eq!(int_width_from_type_name("usize"), Some(IntWidth::Usize));
        assert_eq!(int_width_from_type_name("Int"), None);
        assert_eq!(int_width_from_type_name("int"), None);
        assert_eq!(int_width_from_type_name("bool"), None);

        let src = r#"
#model fn foo(x: u8) -> u8 { x }
#model fn math_id(x: Int) -> Int { x }
"#;
        let su = zil_base::SourceUnit::new(
            zil_base::FileId(1),
            zil_base::ModuleId(1),
            "dom_model_test.zil",
            src,
        );
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "parse failed: {:?}", parsed.diagnostics);
        let mut spec = crate::spec_ir::lower_spec_module("dom_model_test", &parsed.module, &[])
            .expect("lower");
        // Qualify model name as `m.foo` to test short-name fallback `foo(...)`.
        spec.models[0].name = "m.foo".to_owned();

        let env = domain_env_for_models(&spec.models, 64);
        assert!(env.has_callee_domain("m.foo"));
        assert!(env.has_callee_domain("foo"));
        assert!(
            !env.has_callee_domain("math_id"),
            "unbounded Int parameter should not impose a finite range constraint"
        );

        let call_256 = LogicExpr::Call {
            callee: "foo".to_owned(),
            args: vec![int(256)],
            ty: LogicTy::Int(IntWidth::U8),
        };
        let d_256 = domain_of_definition(&call_256, &env);
        assert!(
            !check_smt_valid("d_foo_256", &[], &["true"], &d_256),
            "D(foo(256)) MUST fail: {}",
            d_256.emit_smt()
        );

        let call_255 = LogicExpr::Call {
            callee: "foo".to_owned(),
            args: vec![int(255)],
            ty: LogicTy::Int(IntWidth::U8),
        };
        let d_255 = domain_of_definition(&call_255, &env);
        assert!(
            check_smt_valid("d_foo_255", &[], &["true"], &d_255),
            "D(foo(255)) MUST succeed: {}",
            d_255.emit_smt()
        );
    }
}
