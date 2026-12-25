//! Unified Typed Formal Expression Lowering & Pure Body-IR Inliner (R6).
//!
//! Single source of truth for lowering `FormalExpr` into SMT-LIB across:
//! - ordinary `#spec` contracts (`requires`, `ensures`),
//! - inline Body-IR program-point directives (`#assert`, `#invariant`, `#proof`),
//! - `#protocol` state machines (`after`, `ensures`, `ensures_cancel`), and
//! - standalone lemma/audit/FFI checks.
//!
//! Design invariants:
//! 1. **Fail-closed**: returns `Result<String, String>` everywhere — NEVER silently degrades
//!    unsupported expressions to `"true"`.
//! 2. **Exact machine integer quantifier bounds**:
//!    - `forall x: u8, P(x)` -> `(forall ((x Int)) (=> (and (<= 0 x) (<= x 255)) P(x)))`
//!    - `exists x: u8, P(x)` -> `(exists ((x Int)) (and (and (<= 0 x) (<= x 255)) P(x)))`
//!      covering `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`usize`/`isize` uniformly.
//! 3. **Exact per-place `contribution(obj.field)` lookup**: resolves each `Contribution(...)`
//!    subexpression to its own `(Local, FieldIdx)` delta independently (never aliases multiple fields).
//! 4. **Exact truncating division/remainder**: delegates to `smt_trunc_div`/`smt_trunc_rem`
//!    matching `zil-interp/src/arith.rs`.

use crate::smt::{smt_trunc_div, smt_trunc_rem};
use crate::verify::{SymEnv, peel_adt_id};
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    Callee, FieldIdx, Function, InstructionKind, Local, Module as IrModule, PlaceRoot, Terminator,
    TyId, TyKind,
};
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalQuant, FormalUnOp};

/// Maps a ZIL surface formal type name to its SMT-LIB sort.
pub fn smt_sort_for_formal_ty(ty: &str) -> &'static str {
    let t = ty.trim();
    if t == "bool" || t == "Bool" {
        "Bool"
    } else if t.starts_with("Seq<") || t.starts_with("Vec<") || t.starts_with('[') {
        "(Seq Int)"
    } else {
        "Int"
    }
}

/// Returns the exact SMT-LIB range predicate for a machine integer type name (`u8`..`isize`).
/// Unbounded mathematical `int`/`Int`, `bool`, and `Seq<...>` return `None`.
pub fn int_type_range_guard(ty: &str, var: &str) -> Option<String> {
    let (lo, hi) = match ty.trim() {
        "u8" => ("0", "255"),
        "i8" => ("(- 128)", "127"),
        "u16" => ("0", "65535"),
        "i16" => ("(- 32768)", "32767"),
        "u32" => ("0", "4294967295"),
        "i32" => ("(- 2147483648)", "2147483647"),
        "u64" | "usize" => ("0", "18446744073709551615"),
        "i64" | "isize" => ("(- 9223372036854775808)", "9223372036854775807"),
        _ => return None,
    };
    Some(format!("(and (<= {lo} {var}) (<= {var} {hi}))"))
}

pub fn sanitize_smt_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() { "_".to_owned() } else { out }
}

pub(crate) fn find_adt_field_idx(ir: &IrModule, ty: TyId, field_name: &str) -> Option<FieldIdx> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    for v in &adt.variants {
        for (fi, f) in v.fields.iter().enumerate() {
            if f.name == field_name {
                return Some(FieldIdx(fi as u32));
            }
        }
    }
    None
}

pub(crate) fn field_name_for_adt_idx(ir: &IrModule, ty: TyId, fi: FieldIdx) -> Option<String> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    adt.variants
        .first()
        .and_then(|v| v.fields.get(fi.0 as usize))
        .map(|f| f.name.clone())
}

pub(crate) fn param_local_by_name(func: &Function, name: &str) -> Option<Local> {
    for (i, l) in func
        .body
        .locals
        .iter()
        .take(func.body.param_count as usize)
        .enumerate()
    {
        if l.name.as_deref() == Some(name) {
            return Some(Local::from_index(i));
        }
    }
    None
}

/// Resolves a `#spec` path expression (`catalog.items.seq()`, `stats.stops`, `records.seq()`)
/// into its exact Body-IR slot `(param_local, optional_field_idx)`.
pub(crate) fn resolve_vec_source_slot(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, Option<FieldIdx>)> {
    match expr {
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => {
            resolve_vec_source_slot(inner, func, ir)
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if (method == "seq" || method == "view") && args.is_empty() => {
            resolve_vec_source_slot(receiver, func, ir)
        }
        FormalExpr::Ident(name) => param_local_by_name(func, name).map(|l| (l, None)),
        FormalExpr::Field { base, name } => {
            let (ploc, None) = resolve_vec_source_slot(base, func, ir)? else {
                return None;
            };
            let ty = func.body.locals.get(ploc.index())?.ty;
            let fi = find_adt_field_idx(ir, ty, name)?;
            Some((ploc, Some(fi)))
        }
        _ => None,
    }
}

/// Collects EVERY distinct `(Local, FieldIdx)` target referenced inside `contribution(...)`
/// anywhere within `expr` (preserving deterministic discovery order, NEVER truncating to the first!).
pub(crate) fn collect_all_contribution_targets(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
    out: &mut Vec<(Local, FieldIdx)>,
) {
    match expr {
        FormalExpr::Contribution(inner) => {
            if let Some((l, Some(fi))) = resolve_vec_source_slot(inner, func, ir)
                && !out.contains(&(l, fi))
            {
                out.push((l, fi));
            }
        }
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_all_contribution_targets(lhs, func, ir, out);
            collect_all_contribution_targets(rhs, func, ir, out);
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Quant { body: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => {
            collect_all_contribution_targets(expr, func, ir, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_all_contribution_targets(cond, func, ir, out);
            collect_all_contribution_targets(then_br, func, ir, out);
            collect_all_contribution_targets(else_br, func, ir, out);
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            for x in xs {
                collect_all_contribution_targets(x, func, ir, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_all_contribution_targets(receiver, func, ir, out);
            for a in args {
                collect_all_contribution_targets(a, func, ir, out);
            }
        }
        FormalExpr::Slice { base, start, end } => {
            collect_all_contribution_targets(base, func, ir, out);
            if let Some(s) = start {
                collect_all_contribution_targets(s, func, ir, out);
            }
            if let Some(e) = end {
                collect_all_contribution_targets(e, func, ir, out);
            }
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => {}
    }
}

/// Checks whether a formal expression contains any `FormalExpr::Contribution(...)` node.
pub(crate) fn expr_has_contribution(expr: &FormalExpr) -> bool {
    match expr {
        FormalExpr::Contribution(_) => true,
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => expr_has_contribution(lhs) || expr_has_contribution(rhs),
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Quant { body: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => expr_has_contribution(expr),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_has_contribution(cond)
                || expr_has_contribution(then_br)
                || expr_has_contribution(else_br)
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            xs.iter().any(expr_has_contribution)
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            expr_has_contribution(receiver) || args.iter().any(expr_has_contribution)
        }
        FormalExpr::Slice { base, start, end } => {
            expr_has_contribution(base)
                || start.as_deref().is_some_and(expr_has_contribution)
                || end.as_deref().is_some_and(expr_has_contribution)
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

/// Unified typed formal expression evaluator bound to a live program-point `SymEnv`,
/// entry snapshot `entry`, optional `IrModule` / `Function` for pure helper inlining &
/// per-place `contribution(...)` deltas, and optional extra bindings (protocol params,
/// ghost variables, `after` callback args/ret, `#spec` `let` bindings, `result`).
pub(crate) struct FormalEvalCtx<'a> {
    pub cur: &'a SymEnv,
    pub entry: &'a SymEnv,
    pub func: Option<&'a Function>,
    pub ir: Option<&'a IrModule>,
    pub extra: &'a BTreeMap<String, String>,
    pub contrib_deltas: Option<&'a BTreeMap<(Local, FieldIdx), String>>,
    pub declared: &'a mut BTreeMap<String, String>,
    pub bound_vars: BTreeSet<String>,
    pub allow_standalone_idents: bool,
}

impl<'a> FormalEvalCtx<'a> {
    pub fn eval(&mut self, expr: &FormalExpr) -> Result<String, String> {
        self.eval_inner(expr, false)
    }

    fn eval_inner(&mut self, expr: &FormalExpr, use_entry: bool) -> Result<String, String> {
        let env = if use_entry { self.entry } else { self.cur };
        match expr {
            FormalExpr::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
            FormalExpr::Int(v) => {
                if *v < 0 {
                    Ok(format!("(- {})", v.unsigned_abs()))
                } else {
                    Ok(v.to_string())
                }
            }
            FormalExpr::Str(s) => Ok(format!("\"{}\"", s.replace('"', "\"\""))),
            FormalExpr::EmptySeq => Ok("(as seq.empty (Seq Int))".to_owned()),
            FormalExpr::ListLit(xs) => {
                if xs.is_empty() {
                    Ok("(as seq.empty (Seq Int))".to_owned())
                } else if xs.len() == 1 {
                    Ok(format!(
                        "(seq.unit {})",
                        self.eval_inner(&xs[0], use_entry)?
                    ))
                } else {
                    let mut parts = Vec::with_capacity(xs.len());
                    for x in xs {
                        parts.push(format!("(seq.unit {})", self.eval_inner(x, use_entry)?));
                    }
                    Ok(format!("(seq.++ {})", parts.join(" ")))
                }
            }
            FormalExpr::Ident(name) => {
                // 1. Bound quantifier variables ALWAYS shadow locals/fields/ghosts!
                if self.bound_vars.contains(name) {
                    return Ok(name.clone());
                }
                // 2. Extra bindings (protocol params, ghost vars, `after` args, `result`, `cancelled`, `let` bindings).
                //    When inside `old(...)`, prefer `entry` locals/fields over mutable current bindings unless `extra` holds a snapshot/param!
                if !use_entry && let Some(v) = self.extra.get(name) {
                    return Ok(v.clone());
                }
                if let Some(&loc) = env.name_to_local.get(name) {
                    let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                    if let Some(v) = env.local_expr.get(&loc) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = env.local_expr.get(&root) {
                        return Ok(v.clone());
                    }
                }
                if let Some(v) = self.extra.get(name) {
                    return Ok(v.clone());
                }
                if name == "result" {
                    self.declared
                        .entry("result".to_owned())
                        .or_insert_with(|| "Int".to_owned());
                    return Ok("result".to_owned());
                }
                if self.allow_standalone_idents {
                    self.declared
                        .entry(name.clone())
                        .or_insert_with(|| "Int".to_owned());
                    return Ok(name.clone());
                }
                // Fallback for unresolved symbolic identifier (e.g., parameter-less free symbol):
                // declare as Int so SMT does not crash on unknown symbol, while preserving exact name.
                self.declared
                    .entry(name.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(name.clone())
            }
            FormalExpr::Deref(inner) => self.eval_inner(inner, use_entry),
            FormalExpr::Old(inner) => self.eval_inner(inner, true),
            FormalExpr::Final(inner) => {
                let s = self.eval_inner(inner, use_entry)?;
                Ok(format!("final_{}", sanitize_smt_ident(&s)))
            }
            FormalExpr::Contribution(inner) => {
                // R7: Resolve EACH `contribution(obj.field)` to its OWN `(Local, FieldIdx)` delta!
                if let (Some(deltas), Some(func), Some(ir)) =
                    (self.contrib_deltas, self.func, self.ir)
                {
                    let Some((cloc, Some(cfi))) = resolve_vec_source_slot(inner, func, ir) else {
                        return Err(format!(
                            "cannot resolve `contribution(...)` target `{inner:?}` to a struct field in `{}`",
                            func.name
                        ));
                    };
                    let Some(delta_smt) = deltas.get(&(cloc, cfi)) else {
                        return Err(format!(
                            "missing arithmetic delta for `contribution(...)` target ({cloc:?}, {cfi:?}) in `{}`",
                            func.name
                        ));
                    };
                    return Ok(delta_smt.clone());
                }
                let inner_s = self.eval_inner(inner, use_entry)?;
                let sym = format!("contrib_{}", sanitize_smt_ident(&inner_s));
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(sym)
            }
            FormalExpr::Field { base, name } => {
                if let Some(field_val) = self.resolve_field_smt(base, name, use_entry) {
                    return Ok(field_val);
                }
                // Check `extra` for dotted key (e.g. `req.gen` or `catalog.items`).
                if let Some(path) = formal_field_path(expr)
                    && let Some(v) = self.extra.get(&path)
                {
                    return Ok(v.clone());
                }
                let b = self.eval_inner(base, use_entry)?;
                let sym = format!("{}_{name}", sanitize_smt_ident(&b));
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(sym)
            }
            FormalExpr::Unary { op, expr } => {
                let inner = self.eval_inner(expr, use_entry)?;
                match op {
                    FormalUnOp::Not => Ok(format!("(not {inner})")),
                    FormalUnOp::Neg => Ok(format!("(- {inner})")),
                }
            }
            FormalExpr::Binary { op, lhs, rhs } => {
                let l = self.eval_inner(lhs, use_entry)?;
                let r = self.eval_inner(rhs, use_entry)?;
                Ok(match op {
                    FormalBinOp::Add => format!("(+ {l} {r})"),
                    FormalBinOp::Sub => format!("(- {l} {r})"),
                    FormalBinOp::Mul => format!("(* {l} {r})"),
                    FormalBinOp::Div => smt_trunc_div(&l, &r),
                    FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                    FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
                    FormalBinOp::Eq => format!("(= {l} {r})"),
                    FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                    FormalBinOp::Lt => format!("(< {l} {r})"),
                    FormalBinOp::Le => format!("(<= {l} {r})"),
                    FormalBinOp::Gt => format!("(> {l} {r})"),
                    FormalBinOp::Ge => format!("(>= {l} {r})"),
                    FormalBinOp::And => format!("(and {l} {r})"),
                    FormalBinOp::Or => format!("(or {l} {r})"),
                    FormalBinOp::Implies => format!("(=> {l} {r})"),
                    FormalBinOp::Iff => format!("(= {l} {r})"),
                })
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => Ok(format!(
                "(ite {} {} {})",
                self.eval_inner(cond, use_entry)?,
                self.eval_inner(then_br, use_entry)?,
                self.eval_inner(else_br, use_entry)?
            )),
            FormalExpr::Index { base, index } => Ok(format!(
                "(seq.nth {} {})",
                self.eval_inner(base, use_entry)?,
                self.eval_inner(index, use_entry)?
            )),
            FormalExpr::Slice { base, start, end } => {
                let b = self.eval_inner(base, use_entry)?;
                let s = match start {
                    Some(x) => self.eval_inner(x, use_entry)?,
                    None => "0".to_owned(),
                };
                let len = match end {
                    Some(e) => format!("(- {} {s})", self.eval_inner(e, use_entry)?),
                    None => format!("(- (seq.len {b}) {s})"),
                };
                Ok(format!("(seq.extract {b} {s} {len})"))
            }
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => {
                if method == "empty"
                    && args.is_empty()
                    && matches!(receiver.as_ref(), FormalExpr::Ident(id) if id == "Seq")
                {
                    return Ok("(as seq.empty (Seq Int))".to_owned());
                }
                match method.as_str() {
                    "seq" | "view" if args.is_empty() => self.eval_inner(receiver, use_entry),
                    "len" if args.is_empty() => {
                        let r = self.eval_inner(receiver, use_entry)?;
                        Ok(format!("(seq.len {r})"))
                    }
                    "is_prefix_of" if args.len() == 1 => {
                        let r = self.eval_inner(receiver, use_entry)?;
                        let a = self.eval_inner(&args[0], use_entry)?;
                        Ok(format!("(seq.prefixof {r} {a})"))
                    }
                    _ => {
                        if let Some(inlined) =
                            self.try_inline_pure_method(receiver, method, args, use_entry)?
                        {
                            return Ok(inlined);
                        }
                        Err(format!(
                            "unsupported method call `.{method}(...)` in typed formal expression lowering"
                        ))
                    }
                }
            }
            FormalExpr::Call { callee, args } => {
                if callee == "empty" && args.is_empty() {
                    return Ok("(as seq.empty (Seq Int))".to_owned());
                }
                // Try pure IR helper function inlining first if `ir` is available.
                if let Some(ir) = self.ir
                    && let Some(inlined) =
                        self.try_inline_pure_free_fn(ir, callee, args, use_entry)?
                {
                    return Ok(inlined);
                }
                if args.is_empty() {
                    if let Some(v) = self.extra.get(callee) {
                        return Ok(v.clone());
                    }
                    Ok(callee.clone())
                } else {
                    let mut rendered = Vec::with_capacity(args.len());
                    for a in args {
                        rendered.push(self.eval_inner(a, use_entry)?);
                    }
                    Ok(format!("({callee} {})", rendered.join(" ")))
                }
            }
            FormalExpr::Quant {
                kind,
                var,
                ty,
                body,
            } => {
                let q = match kind {
                    FormalQuant::Forall => "forall",
                    FormalQuant::Exists => "exists",
                };
                let sort = smt_sort_for_formal_ty(ty);
                let prev = self.bound_vars.insert(var.clone());
                let body_smt = self.eval_inner(body, use_entry);
                if prev {
                    self.bound_vars.remove(var);
                }
                let b = body_smt?;
                // R6: Machine integer types ALWAYS carry exact domain guards!
                if let Some(guard) = int_type_range_guard(ty, var) {
                    let guarded = match kind {
                        FormalQuant::Forall => format!("(=> {guard} {b})"),
                        FormalQuant::Exists => format!("(and {guard} {b})"),
                    };
                    Ok(format!("({q} (({var} Int)) {guarded})"))
                } else {
                    Ok(format!("({q} (({var} {sort})) {b})"))
                }
            }
            FormalExpr::Lambda { .. } => {
                Err("lambda expression cannot be directly lowered to an SMT term".to_owned())
            }
        }
    }

    fn resolve_field_smt(&self, base: &FormalExpr, field: &str, use_entry: bool) -> Option<String> {
        let env = if use_entry { self.entry } else { self.cur };
        match base {
            FormalExpr::Ident(base_name) => {
                let &loc = env.name_to_local.get(base_name)?;
                let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                let &fi = env.adt_field_names.get(&(root, field.to_owned()))?;
                env.field_expr.get(&(root, fi)).cloned()
            }
            FormalExpr::Deref(inner) => self.resolve_field_smt(inner, field, use_entry),
            FormalExpr::Old(inner) => self.resolve_field_smt(inner, field, true),
            _ => None,
        }
    }

    fn try_inline_pure_method(
        &mut self,
        receiver: &FormalExpr,
        method: &str,
        args: &[FormalExpr],
        use_entry: bool,
    ) -> Result<Option<String>, String> {
        let Some(ir) = self.ir else {
            return Ok(None);
        };
        let env = if use_entry { self.entry } else { self.cur };
        let recv_name = match receiver {
            FormalExpr::Ident(n) => n.as_str(),
            FormalExpr::Deref(inner) => match inner.as_ref() {
                FormalExpr::Ident(n) => n.as_str(),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let Some(&recv_loc) = env.name_to_local.get(recv_name) else {
            return Ok(None);
        };
        let root_loc = env
            .ref_alias
            .get(&recv_loc)
            .map(|(r, _)| *r)
            .unwrap_or(recv_loc);
        let Some(&adt_id) = env.local_adt.get(&root_loc) else {
            return Ok(None);
        };
        let adt_name = &ir.tys.adt(adt_id).name;
        let adt_short = adt_name.rsplit(['.', ':']).next().unwrap_or(adt_name);
        let matches_fn = |f: &Function| {
            let segs: Vec<&str> = f.name.split(['.', ':']).filter(|s| !s.is_empty()).collect();
            segs.len() >= 2
                && segs[segs.len() - 1] == method
                && (segs[segs.len() - 2] == adt_short || segs[segs.len() - 2] == adt_name)
        };
        let candidates: Vec<&Function> = ir.functions.iter().filter(|f| matches_fn(f)).collect();
        if candidates.len() != 1 {
            return Ok(None);
        }
        let callee_fn = candidates[0];
        if callee_fn.body.param_count as usize != args.len() + 1 {
            return Ok(None);
        }
        let mut arg_smts = Vec::with_capacity(args.len());
        for a in args {
            arg_smts.push(self.eval_inner(a, use_entry)?);
        }
        Ok(inline_pure_method_on_receiver(
            ir,
            callee_fn,
            env,
            root_loc,
            &arg_smts,
            self.declared,
        ))
    }

    fn try_inline_pure_free_fn(
        &mut self,
        ir: &IrModule,
        callee: &str,
        args: &[FormalExpr],
        use_entry: bool,
    ) -> Result<Option<String>, String> {
        let candidates: Vec<&Function> = ir
            .functions
            .iter()
            .filter(|f| {
                f.name == callee
                    || f.name
                        .split(['.', ':'])
                        .next_back()
                        .is_some_and(|s| s == callee)
            })
            .collect();
        if candidates.len() != 1 {
            return Ok(None);
        }
        let callee_fn = candidates[0];
        if callee_fn.body.param_count as usize != args.len() {
            return Ok(None);
        }
        let mut arg_smts = Vec::with_capacity(args.len());
        for a in args {
            arg_smts.push(self.eval_inner(a, use_entry)?);
        }
        Ok(inline_pure_fn_with_args(
            ir,
            callee_fn,
            &arg_smts,
            None,
            self.declared,
        ))
    }
}

fn formal_field_path(e: &FormalExpr) -> Option<String> {
    match e {
        FormalExpr::Ident(s) => Some(s.clone()),
        FormalExpr::Field { base, name } => Some(format!("{}.{name}", formal_field_path(base)?)),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => formal_field_path(inner),
        _ => None,
    }
}

/// Standalone fail-closed SMT expression encoder (used by `smt.rs`, `kernel.rs`, `unsafe_drop.rs`,
/// and `protocol.rs::audit_protocol_spec_clauses`). Shares the exact same `FormalEvalCtx`
/// (including machine integer quantifier range guards!).
pub fn eval_standalone_formal_expr(expr: &FormalExpr) -> Result<String, String> {
    let empty_env = SymEnv::default();
    let empty_extra = BTreeMap::new();
    let mut declared = BTreeMap::new();
    let mut ctx = FormalEvalCtx {
        cur: &empty_env,
        entry: &empty_env,
        func: None,
        ir: None,
        extra: &empty_extra,
        contrib_deltas: None,
        declared: &mut declared,
        bound_vars: BTreeSet::new(),
        allow_standalone_idents: true,
    };
    ctx.eval(expr)
}

/// Pure, loop-free Body-IR function evaluator producing a single SMT expression (`ite` tree).
/// Returns `None` if `callee_fn` has loops, side effects, calls, or exceeds depth 16.
pub(crate) fn inline_pure_method_on_receiver(
    ir: &IrModule,
    callee_fn: &Function,
    caller_env: &SymEnv,
    receiver_root: Local,
    arg_smts: &[String],
    out_declared: &mut BTreeMap<String, String>,
) -> Option<String> {
    let mut cenv = SymEnv::from_function(callee_fn, ir);
    // Map `self` (Local(0)) fields in `callee_fn` directly to `caller_env`'s live field values!
    for ((loc, fname), &caller_fi) in &caller_env.adt_field_names {
        if *loc == receiver_root
            && let Some(val) = caller_env.field_expr.get(&(receiver_root, caller_fi))
            && let Some(&callee_fi) = cenv.adt_field_names.get(&(Local(0), fname.clone()))
        {
            cenv.field_expr.insert((Local(0), callee_fi), val.clone());
        }
    }
    for (idx, a) in arg_smts.iter().enumerate() {
        cenv.local_expr
            .insert(Local::from_index(idx + 1), a.clone());
    }
    let expr = eval_pure_ir_block(callee_fn, 0, cenv, 0, &mut BTreeSet::new())?;
    for (k, v) in &caller_env.declared {
        out_declared.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Some(expr)
}

/// Pure, loop-free Body-IR function evaluator for free functions (such as `pick_row(r, tag)`).
/// When `elem_param_prefix` is `Some(prefix)`, parameter 0's ADT fields are bound to
/// `<prefix>_<field_name>` (e.g. `__elem_seq_no`) so model predicates and loop predicates
/// produce semantically comparable SMT formulas!
pub(crate) fn inline_pure_fn_with_args(
    ir: &IrModule,
    callee_fn: &Function,
    arg_smts: &[String],
    elem_param_prefix: Option<&str>,
    out_declared: &mut BTreeMap<String, String>,
) -> Option<String> {
    let mut cenv = SymEnv::from_function(callee_fn, ir);
    if let Some(prefix) = elem_param_prefix
        && let Some(ld0) = callee_fn.body.locals.first()
        && let Some(adt_id) = peel_adt_id(&ir.tys, ld0.ty)
        && let Some(v) = ir.tys.adt(adt_id).variants.first()
    {
        for (fi, f) in v.fields.iter().enumerate() {
            let fidx = FieldIdx(fi as u32);
            let sym = format!("{prefix}_{}", sanitize_smt_ident(&f.name));
            let sort = if matches!(ir.tys.get(f.ty), Some(TyKind::Bool)) {
                "Bool"
            } else {
                "Int"
            };
            cenv.field_expr.insert((Local(0), fidx), sym.clone());
            out_declared.entry(sym).or_insert_with(|| sort.to_owned());
        }
    }
    for (idx, a) in arg_smts.iter().enumerate() {
        let param_idx = if elem_param_prefix.is_some() {
            idx + 1
        } else {
            idx
        };
        if param_idx < callee_fn.body.param_count as usize {
            cenv.local_expr
                .insert(Local::from_index(param_idx), a.clone());
        }
    }
    eval_pure_ir_block(callee_fn, 0, cenv, 0, &mut BTreeSet::new())
}

fn eval_pure_ir_block(
    func: &Function,
    bi: usize,
    mut env: SymEnv,
    depth: usize,
    visiting: &mut BTreeSet<usize>,
) -> Option<String> {
    if depth > 16 || !visiting.insert(bi) {
        return None;
    }
    let blk = func.body.blocks.get(bi)?;
    for inst in &blk.instructions {
        if let InstructionKind::Assign { dest, value } = &inst.kind {
            // Pure helpers must not mutate fields!
            if dest.as_local().is_none()
                && matches!(dest.root, PlaceRoot::Local(_))
                && !dest.projections.is_empty()
            {
                visiting.remove(&bi);
                return None;
            }
            env.step_assign(dest, value);
        }
    }
    let res = match &blk.terminator {
        Terminator::Return { value } => Some(env.operand_smt(value)),
        Terminator::Goto { target } => {
            eval_pure_ir_block(func, target.index(), env, depth + 1, visiting)
        }
        Terminator::Assert { target, .. } => {
            eval_pure_ir_block(func, target.index(), env, depth + 1, visiting)
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            let d = env.operand_smt(discr);
            let is_bool = env.is_bool_operand(discr);
            let mut acc =
                eval_pure_ir_block(func, otherwise.index(), env.clone(), depth + 1, visiting)?;
            for (val, tgt) in arms.iter().rev() {
                let br_val =
                    eval_pure_ir_block(func, tgt.index(), env.clone(), depth + 1, visiting)?;
                let cond = if is_bool {
                    if *val != 0 {
                        d.clone()
                    } else {
                        format!("(not {d})")
                    }
                } else {
                    format!("(= {d} {val})")
                };
                acc = format!("(ite {cond} {br_val} {acc})");
            }
            Some(acc)
        }
        Terminator::Call {
            callee: Callee::Intrinsic(_),
            ..
        }
        | Terminator::Call { .. }
        | Terminator::Unreachable
        | Terminator::Trap(_) => None,
    };
    visiting.remove(&bi);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smt::{SmtSolver, SmtVc, check_vc};

    #[test]
    fn r6_typed_quantifiers_enforce_machine_integer_bounds() {
        let mk_quant = |kind: FormalQuant, ty: &str, op: FormalBinOp, rhs: i64| FormalExpr::Quant {
            kind,
            var: "x".to_owned(),
            ty: ty.to_owned(),
            body: Box::new(FormalExpr::Binary {
                op,
                lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                rhs: Box::new(FormalExpr::Int(rhs)),
            }),
        };

        let cases = [
            (
                "exists_u8_eq_7",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Eq, 7),
                true,
            ),
            (
                "exists_u8_lt_0",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Lt, 0),
                false,
            ),
            (
                "exists_u8_eq_256",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Eq, 256),
                false,
            ),
            (
                "forall_u8_ge_0",
                mk_quant(FormalQuant::Forall, "u8", FormalBinOp::Ge, 0),
                true,
            ),
            (
                "forall_u8_le_255",
                mk_quant(FormalQuant::Forall, "u8", FormalBinOp::Le, 255),
                true,
            ),
            (
                "forall_i8_ge_neg128",
                mk_quant(FormalQuant::Forall, "i8", FormalBinOp::Ge, -128),
                true,
            ),
            (
                "exists_i8_eq_128",
                mk_quant(FormalQuant::Exists, "i8", FormalBinOp::Eq, 128),
                false,
            ),
        ];

        for (label, expr, expect_proved) in cases {
            let smt = eval_standalone_formal_expr(&expr).expect("encode typed quantifier");
            let vc = SmtVc {
                name: label.to_owned(),
                logic: "ALL".to_owned(),
                declarations: Vec::new(),
                hypotheses: vec!["true".to_owned()],
                conclusion: smt.clone(),
                allow_vacuous: false,
            };
            let res = check_vc(&vc, SmtSolver::Z3, false);
            assert_eq!(
                res.is_proved(false),
                expect_proved,
                "R6 `{label}` expected proved={expect_proved}, smt={smt}, res={res:?}"
            );
        }
    }
}
