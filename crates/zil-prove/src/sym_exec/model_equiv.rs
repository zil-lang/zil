//! Pure model function transforms, semantic equivalence proofs, and SMT helper utilities.

use super::*;

#[derive(Clone, Debug)]
pub(crate) struct ModelTransform {
    /// Canonical SMT boolean predicate over element fields (`"true"`, `"(= __elem_seq_no 1)"`,
    /// `"(pred_matches_query __elem req_query)"`, etc.).
    pub pred_smt: String,
    /// Declarations referenced by `pred_smt` (e.g. `__elem_seq_no -> Int`).
    pub pred_decls: BTreeMap<String, String>,
    /// Extracted field name (`Some("seq_no")`, `Some("id")`, or `None` for identity).
    pub map_field: Option<String>,
    /// Canonical SMT symbol tag (unified whenever two transforms are proved SMT-equivalent!).
    pub op_tag: String,
}

impl ModelTransform {
    pub(super) fn slice_sym(&self, src_key: &str, lo_key: &str, hi_key: &str) -> String {
        format!("mseq_{}_{src_key}_{lo_key}_{hi_key}", self.op_tag)
    }
}

#[derive(Clone, Debug)]
pub(super) struct SpecModelBinding {
    pub(super) var_name: String,
    pub(super) src_slot: VecSlot,
    pub(super) src_key: String,
    pub(super) transform: ModelTransform,
}

pub(super) fn fnv1a_64_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub(super) fn subst_formal_expr(
    e: &FormalExpr,
    subst: &BTreeMap<String, FormalExpr>,
) -> FormalExpr {
    match e {
        FormalExpr::Ident(name) => subst.get(name).cloned().unwrap_or_else(|| e.clone()),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_expr(expr, subst)),
        },
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(subst_formal_expr(expr, subst)),
            ty: ty.clone(),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_expr(lhs, subst)),
            rhs: Box::new(subst_formal_expr(rhs, subst)),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_formal_expr(base, subst)),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => FormalExpr::Deref(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Old(inner) => FormalExpr::Old(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Final(inner) => FormalExpr::Final(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Contribution(inner) => {
            FormalExpr::Contribution(Box::new(subst_formal_expr(inner, subst)))
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_formal_expr(base, subst)),
            index: Box::new(subst_formal_expr(index, subst)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_formal_expr(base, subst)),
            start: start
                .as_ref()
                .map(|x| Box::new(subst_formal_expr(x, subst))),
            end: end.as_ref().map(|x| Box::new(subst_formal_expr(x, subst))),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args.iter().map(|a| subst_formal_expr(a, subst)).collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_formal_expr(receiver, subst)),
            method: method.clone(),
            args: args.iter().map(|a| subst_formal_expr(a, subst)).collect(),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_formal_expr(cond, subst)),
            then_br: Box::new(subst_formal_expr(then_br, subst)),
            else_br: Box::new(subst_formal_expr(else_br, subst)),
        },
        FormalExpr::ListLit(xs) => {
            FormalExpr::ListLit(xs.iter().map(|x| subst_formal_expr(x, subst)).collect())
        }
        FormalExpr::Lambda { params, body } => {
            let mut inner_subst = subst.clone();
            for p in params {
                inner_subst.remove(p);
            }
            FormalExpr::Lambda {
                params: params.clone(),
                body: Box::new(subst_formal_expr(body, &inner_subst)),
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let mut inner_subst = subst.clone();
            inner_subst.remove(var);
            FormalExpr::Quant {
                kind: *kind,
                var: var.clone(),
                ty: ty.clone(),
                body: Box::new(subst_formal_expr(body, &inner_subst)),
            }
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            e.clone()
        }
    }
}

pub(super) fn extract_lambda_field(e: &FormalExpr) -> Option<String> {
    if let FormalExpr::Lambda { params, body } = e
        && params.len() == 1
        && let FormalExpr::Field { base, name } = body.as_ref()
        && matches!(base.as_ref(), FormalExpr::Ident(p) if p == &params[0])
    {
        return Some(name.clone());
    }
    None
}

/// Evaluates a filter lambda `r => E(r)` over canonical element symbol `__elem` (and fields
/// `__elem_<field>`), inlining pure Body-IR predicates (`pick_row(r, 1)` -> `(= __elem_seq_no 1)`)
/// so `r => pick_row(r, 1)` and `r => r.seq_no == 1` produce IDENTICAL semantic SMT predicates!
pub(super) fn eval_filter_lambda_smt(
    lambda: &FormalExpr,
    entry_env: &SymEnv,
    ir: &IrModule,
    decls: &mut BTreeMap<String, String>,
) -> Option<String> {
    let FormalExpr::Lambda { params, body } = lambda else {
        return None;
    };
    if params.len() != 1 {
        return None;
    }
    let elem_var = &params[0];
    eval_elem_pred_expr(body, elem_var, entry_env, ir, decls)
}

pub(super) fn eval_elem_pred_expr(
    expr: &FormalExpr,
    elem_var: &str,
    entry_env: &SymEnv,
    ir: &IrModule,
    decls: &mut BTreeMap<String, String>,
) -> Option<String> {
    match expr {
        FormalExpr::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        FormalExpr::Int(v) => Some(v.to_smt_str()),
        FormalExpr::Ident(n) if n == elem_var => {
            decls
                .entry("__elem".to_owned())
                .or_insert_with(|| "Int".to_owned());
            Some("__elem".to_owned())
        }
        FormalExpr::Field { base, name } if matches!(base.as_ref(), FormalExpr::Ident(n) if n == elem_var) =>
        {
            let sym = format!("__elem_{}", sanitize_smt_ident(name));
            decls.entry(sym.clone()).or_insert_with(|| "Int".to_owned());
            Some(sym)
        }
        FormalExpr::Deref(inner) => eval_elem_pred_expr(inner, elem_var, entry_env, ir, decls),
        FormalExpr::Unary { op, expr } => {
            let inner = eval_elem_pred_expr(expr, elem_var, entry_env, ir, decls)?;
            match op {
                zil_syntax::formal::FormalUnOp::Not => Some(format!("(not {inner})")),
                zil_syntax::formal::FormalUnOp::Neg => Some(format!("(- {inner})")),
                zil_syntax::formal::FormalUnOp::WrappingNeg
                | zil_syntax::formal::FormalUnOp::BitNot => None,
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = eval_elem_pred_expr(lhs, elem_var, entry_env, ir, decls)?;
            let r = eval_elem_pred_expr(rhs, elem_var, entry_env, ir, decls)?;
            match op {
                FormalBinOp::Add => Some(format!("(+ {l} {r})")),
                FormalBinOp::Sub => Some(format!("(- {l} {r})")),
                FormalBinOp::Mul => Some(format!("(* {l} {r})")),
                FormalBinOp::Div => Some(crate::smt::smt_trunc_div(&l, &r)),
                FormalBinOp::Mod => Some(crate::smt::smt_trunc_rem(&l, &r)),
                FormalBinOp::Eq => Some(format!("(= {l} {r})")),
                FormalBinOp::Ne => Some(format!("(not (= {l} {r}))")),
                FormalBinOp::Lt => Some(format!("(< {l} {r})")),
                FormalBinOp::Le => Some(format!("(<= {l} {r})")),
                FormalBinOp::Gt => Some(format!("(> {l} {r})")),
                FormalBinOp::Ge => Some(format!("(>= {l} {r})")),
                FormalBinOp::And => Some(format!("(and {l} {r})")),
                FormalBinOp::Or => Some(format!("(or {l} {r})")),
                FormalBinOp::Implies => Some(format!("(=> {l} {r})")),
                FormalBinOp::Iff => Some(format!("(= {l} {r})")),
                FormalBinOp::Concat => Some(format!("(seq.++ {l} {r})")),
                FormalBinOp::WrappingAdd
                | FormalBinOp::WrappingSub
                | FormalBinOp::WrappingMul
                | FormalBinOp::BitAnd
                | FormalBinOp::BitOr
                | FormalBinOp::BitXor
                | FormalBinOp::Shl
                | FormalBinOp::Shr => None,
            }
        }
        FormalExpr::Call { callee, args }
            if args
                .first()
                .is_some_and(|a| matches!(a, FormalExpr::Ident(n) if n == elem_var)) =>
        {
            let mut extra_smts = Vec::new();
            let empty_extra = BTreeMap::new();
            for a in args.iter().skip(1) {
                let mut ctx = FormalEvalCtx {
                    cur: entry_env,
                    entry: entry_env,
                    func: None,
                    ir: Some(ir),
                    extra: &empty_extra,
                    contrib_deltas: None,
                    declared: decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                extra_smts.push(ctx.lower_and_emit(a).ok()?);
            }
            // Try pure Body-IR inlining first (e.g. `pick_row(r, 1)` -> `(= __elem_seq_no 1)`)!
            let matching_fns: Vec<&Function> = ir
                .functions
                .iter()
                .filter(|f| {
                    f.name == *callee
                        || f.name.split(['.', ':']).next_back() == Some(callee.as_str())
                })
                .collect();
            if matching_fns.len() == 1
                && let Some(inlined) = inline_pure_fn_with_args_for_width(
                    ir,
                    matching_fns[0],
                    &extra_smts,
                    Some("__elem"),
                    entry_env.pointer_width,
                    decls,
                )
            {
                return Some(inlined);
            }
            // Otherwise preserve uninterpreted predicate call WITH ALL extra args!
            let mut parts = vec![
                format!("pred_{}", sanitize_smt_ident(callee)),
                "__elem".to_owned(),
            ];
            parts.extend(extra_smts);
            Some(format!("({})", parts.join(" ")))
        }
        _ => {
            let empty_extra = BTreeMap::new();
            let mut ctx = FormalEvalCtx {
                cur: entry_env,
                entry: entry_env,
                func: None,
                ir: Some(ir),
                extra: &empty_extra,
                contrib_deltas: None,
                declared: decls,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: false,
            };
            ctx.lower_and_emit(expr).ok()
        }
    }
}

pub(super) fn canonical_transform_tag(pred_smt: &str, map_field: Option<&str>) -> String {
    let field_part = map_field
        .map(|f| format!("map_{}", sanitize_smt_ident(f)))
        .unwrap_or_else(|| "id".to_owned());
    if pred_smt == "true" {
        field_part
    } else {
        format!("flt_{}_{field_part}", fnv1a_64_hex(pred_smt))
    }
}

pub(super) fn extract_model_transform(
    md: &ModelFnDecl,
    spec_call_args: &[FormalExpr],
    entry_env: &SymEnv,
    ir: &IrModule,
) -> Option<ModelTransform> {
    let body = md.body.as_ref()?;
    let mut param_subst: BTreeMap<String, FormalExpr> = BTreeMap::new();
    for ((pname, _), aexpr) in md.params.iter().zip(spec_call_args.iter()) {
        param_subst.insert(pname.clone(), aexpr.clone());
    }
    let seq_param_name = md.params.first().map(|(n, _)| n.as_str());

    match body {
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if method == "map" && args.len() == 1 => {
            let field = extract_lambda_field(&args[0])?;
            match receiver.as_ref() {
                FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
                    let pred_smt = "true".to_owned();
                    let op_tag = canonical_transform_tag(&pred_smt, Some(&field));
                    Some(ModelTransform {
                        pred_smt,
                        pred_decls: BTreeMap::new(),
                        map_field: Some(field),
                        op_tag,
                    })
                }
                FormalExpr::MethodCall {
                    receiver: inner_r,
                    method: r_method,
                    args: r_args,
                } if r_method == "filter" && r_args.len() == 1 => {
                    let inner_ok = matches!(
                        inner_r.as_ref(),
                        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str())
                    );
                    if !inner_ok {
                        let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                        return Some(ModelTransform {
                            pred_smt: format!("__custom_{sig}"),
                            pred_decls: BTreeMap::new(),
                            map_field: Some(field.clone()),
                            op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
                        });
                    }
                    let sub_lambda = subst_formal_expr(&r_args[0], &param_subst);
                    let mut decls = BTreeMap::new();
                    let pred_smt = eval_filter_lambda_smt(&sub_lambda, entry_env, ir, &mut decls)
                        .unwrap_or_else(|| {
                            format!("__custom_{}", fnv1a_64_hex(&format!("{sub_lambda:?}")))
                        });
                    let op_tag = canonical_transform_tag(&pred_smt, Some(&field));
                    Some(ModelTransform {
                        pred_smt,
                        pred_decls: decls,
                        map_field: Some(field),
                        op_tag,
                    })
                }
                _ => {
                    let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                    Some(ModelTransform {
                        pred_smt: format!("__custom_{sig}"),
                        pred_decls: BTreeMap::new(),
                        map_field: Some(field),
                        op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
                    })
                }
            }
        }
        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
            Some(ModelTransform {
                pred_smt: "true".to_owned(),
                pred_decls: BTreeMap::new(),
                map_field: None,
                op_tag: "id".to_owned(),
            })
        }
        _ => {
            let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
            Some(ModelTransform {
                pred_smt: format!("__custom_{sig}"),
                pred_decls: BTreeMap::new(),
                map_field: None,
                op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
            })
        }
    }
}

pub(super) enum ModelEquivOutcome {
    NotEquivalent,
    SyntacticEqual,
    SmtChecked(Box<(SmtVc, VcResult, ProofOrigin, ProofGoalKey)>),
}

/// Semantic predicate equivalence check:
/// enforces `strict` (requiring Alethe proof verification when `--strict` is active) and returns
/// `(SmtVc, VcResult, ProofOrigin, ProofGoalKey)` so EVERY relied-upon SMT equivalence proof is
/// logged in `TrustLedger` and safely replayed via `ProofReuseCache`!
#[allow(clippy::too_many_arguments)]
pub(super) fn transforms_semantically_equivalent(
    fn_name: &str,
    a: &ModelTransform,
    b: &ModelTransform,
    dependency_slice_fp: zil_base::Fingerprint,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
) -> ModelEquivOutcome {
    if a.map_field != b.map_field {
        return ModelEquivOutcome::NotEquivalent;
    }
    if a.pred_smt == b.pred_smt {
        return ModelEquivOutcome::SyntacticEqual;
    }
    // Uninterpreted predicates with different names or extra args are distinct unless proved equal.
    if a.pred_smt.contains("(pred_") || b.pred_smt.contains("(pred_") {
        return ModelEquivOutcome::NotEquivalent;
    }
    if a.pred_smt.starts_with("__custom_") || b.pred_smt.starts_with("__custom_") {
        return ModelEquivOutcome::NotEquivalent;
    }
    let mut decls = BTreeMap::new();
    for (k, v) in &a.pred_decls {
        decls.insert(k.clone(), v.clone());
    }
    for (k, v) in &b.pred_decls {
        decls.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let tag = fnv1a_64_hex(&format!("{}=={}", a.pred_smt, b.pred_smt));
    let vc = SmtVc {
        name: format!("model_equiv::{fn_name}::{tag}"),
        logic: "QF_LIA".to_owned(),
        declarations: decls
            .into_iter()
            .map(|(k, s)| format!("(declare-const {k} {s})"))
            .collect(),
        hypotheses: vec!["true".to_owned()],
        conclusion: format!("(= {} {})", a.pred_smt, b.pred_smt),
        allow_vacuous: false,
    };
    let goal_key = ProofGoalKey {
        owner_def: fn_name.to_owned(),
        program_point: "model_equiv".to_owned(),
        obligation_kind: "model_equiv".to_owned(),
        path_id: tag,
        exit_phase: "body".to_owned(),
    };
    let (res, origin) = check_vc_with_cache(
        &vc,
        &goal_key,
        dependency_slice_fp,
        pointer_width,
        solver,
        strict,
        cache,
        Some(stats),
    );
    if res.is_proved(strict) {
        ModelEquivOutcome::SmtChecked(Box::new((vc, res, origin, goal_key)))
    } else {
        ModelEquivOutcome::NotEquivalent
    }
}

pub(super) fn slot_key_name(func: &Function, ir: &IrModule, slot: VecSlot) -> String {
    let base = func
        .body
        .locals
        .get(slot.0.index())
        .and_then(|l| l.name.as_deref())
        .unwrap_or("src");
    if let Some(fi) = slot.1 {
        let base_ty = func.body.locals[slot.0.index()].ty;
        let fname = field_name_for_adt_idx(ir, base_ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
        format!(
            "{}_{}",
            sanitize_smt_ident(base),
            sanitize_smt_ident(&fname)
        )
    } else {
        sanitize_smt_ident(base)
    }
}

pub(super) fn vec_elem_ty(ir: &IrModule, mut ty: TyId) -> Option<TyId> {
    for _ in 0..4 {
        match ir.tys.get(ty)? {
            TyKind::Ref { pointee, .. }
            | TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. } => ty = *pointee,
            TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { element }) => return Some(*element),
            _ => return None,
        }
    }
    None
}

pub(super) fn slot_elem_ty(func: &Function, ir: &IrModule, slot: VecSlot) -> Option<TyId> {
    let base_ty = func.body.locals.get(slot.0.index())?.ty;
    let vec_ty = if let Some(fi) = slot.1 {
        let adt_id = peel_adt_id(&ir.tys, base_ty)?;
        ir.tys
            .adt(adt_id)
            .variants
            .first()?
            .fields
            .get(fi.0 as usize)?
            .ty
    } else {
        base_ty
    };
    vec_elem_ty(ir, vec_ty)
}

// ============================================================================
// Part 4: THE Unified Symbolic Executor & Unified Hoare Loop Inductor (R1–R8)
// ============================================================================

pub(super) fn replace_smt_token(expr: &str, token: &str, replacement: &str) -> String {
    if token.is_empty() {
        return expr.to_owned();
    }
    let bytes = expr.as_bytes();
    let tbytes = token.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(tbytes) {
            let left_ok = i == 0 || matches!(bytes[i - 1], b'(' | b')' | b' ' | b'\t' | b'\n');
            let end = i + tbytes.len();
            let right_ok =
                end == bytes.len() || matches!(bytes[end], b'(' | b')' | b' ' | b'\t' | b'\n');
            if left_ok && right_ok {
                out.push_str(replacement);
                i = end;
                continue;
            }
        }
        let ch = expr[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn smt_mentions_token(smt: &str, token: &str) -> bool {
    let bytes = smt.as_bytes();
    let tb = token.as_bytes();
    if tb.is_empty() || tb.len() > bytes.len() {
        return false;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for i in 0..=(bytes.len() - tb.len()) {
        if &bytes[i..i + tb.len()] == tb {
            let left_ok = i == 0 || !is_id(bytes[i - 1]);
            let right_ok = i + tb.len() == bytes.len() || !is_id(bytes[i + tb.len()]);
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

pub(super) fn collect_ghost_stmt_asserts(stmts: &[GhostStmt], out: &mut Vec<FormalExpr>) {
    for s in stmts {
        match s {
            GhostStmt::Assert(e) => out.push(e.clone()),
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => {
                collect_ghost_stmt_asserts(then_stmts, out);
                collect_ghost_stmt_asserts(else_stmts, out);
            }
            _ => {}
        }
    }
}

pub(super) fn conjoin_exprs(exprs: &[FormalExpr]) -> FormalExpr {
    let mut it = exprs.iter().cloned();
    let Some(mut acc) = it.next() else {
        return FormalExpr::Bool(true);
    };
    for e in it {
        acc = FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs: Box::new(acc),
            rhs: Box::new(e),
        };
    }
    acc
}

pub(super) fn formal_expr_path_string(e: &FormalExpr) -> Option<String> {
    match e {
        FormalExpr::Ident(s) => Some(s.clone()),
        FormalExpr::Field { base, name } => {
            Some(format!("{}.{name}", formal_expr_path_string(base)?))
        }
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => formal_expr_path_string(inner),
        _ => None,
    }
}

/// Extracts the underlying scope/field path for any `stable O` expression, including
/// `xs[0]` -> `xs`, `catalog.items[0]` -> `catalog.items`, `xs.len()` -> `xs`.
pub(super) fn formal_expr_base_path(e: &FormalExpr) -> Option<String> {
    match e {
        FormalExpr::Index { base, .. } => formal_expr_base_path(base),
        FormalExpr::MethodCall { receiver, .. } => formal_expr_base_path(receiver),
        other => formal_expr_path_string(other),
    }
}
