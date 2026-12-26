//! Unified Typed Logic IR, Name/Type Checker, & Pure Body-IR Inliner.
//!
//! Single source of truth for lowering `FormalExpr` into a name-resolved, type-checked
//! [`LogicExpr`] IR and then emitting SMT-LIB across:
//! - ordinary `#spec` contracts (`requires`, `ensures`),
//! - inline Body-IR program-point directives (`#assert`, `#invariant`, `#proof`, `#ghost`),
//! - `#protocol` state machines (`after`, `ensures`, `ensures_cancel`), and
//! - standalone lemma/audit/FFI checks.
//!
//! Design invariants:
//! 1. **Fail-closed & Typed**: performs name resolution and type checking into [`LogicExpr`]
//!    BEFORE emitting SMT-LIB — NEVER silently degrades unsupported expressions to `"true"`,
//!    NEVER silently fabricates unresolved identifiers when a function context is present, and
//!    NEVER accepts unknown/unlisted types (e.g. `forall x: UnlistedType, ...`).
//! 2. **Capture-avoiding unique quantifier variable identity**: every bound variable receives a
//!    fresh collision-free SMT symbol `__qvar_<id>_<name>`, making capture of program parameters
//!    (`x`), internal field symbols (`cell_value`), or outer quantifiers impossible.
//! 3. **Exact machine integer quantifier bounds**:
//!    - `forall x: u8, P(x)` -> `(forall ((__qvar_0_x Int)) (=> (and (<= 0 __qvar_0_x) (<= __qvar_0_x 255)) P(__qvar_0_x)))`
//!    - `exists x: u8, P(x)` -> `(exists ((__qvar_0_x Int)) (and (and (<= 0 __qvar_0_x) (<= __qvar_0_x 255)) P(__qvar_0_x)))`
//!      covering `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`usize`/`isize` uniformly.
//! 4. **Exact per-place `contribution(obj.field)` lookup**: resolves each `Contribution(...)`
//!    subexpression to its own `(Local, FieldIdx)` delta independently (never aliases multiple fields).
//! 5. **Exact truncating division/remainder**: delegates to `smt_trunc_div`/`smt_trunc_rem`
//!    matching `zil-interp/src/arith.rs`.

use crate::smt::{smt_trunc_div, smt_trunc_rem};
use crate::verify::{SymEnv, peel_adt_id};
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    Callee, FieldIdx, Function, InstructionKind, IntTy, Local, Module as IrModule, OpaqueTy,
    Terminator, TyId, TyKind,
};
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalQuant, FormalUnOp};

/// Exact integer width carried by [`LogicTy::Int`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntWidth {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    Usize,
    Isize,
    MathInt,
}

impl IntWidth {
    pub fn range_guard_for_width(self, smt_var: &str, pointer_width: u32) -> Option<String> {
        let pw = crate::reuse::normalize_pointer_width(pointer_width);
        let (lo, hi): (String, String) = match self {
            IntWidth::U8 => ("0".to_owned(), "255".to_owned()),
            IntWidth::I8 => ("(- 128)".to_owned(), "127".to_owned()),
            IntWidth::U16 => ("0".to_owned(), "65535".to_owned()),
            IntWidth::I16 => ("(- 32768)".to_owned(), "32767".to_owned()),
            IntWidth::U32 => ("0".to_owned(), "4294967295".to_owned()),
            IntWidth::I32 => ("(- 2147483648)".to_owned(), "2147483647".to_owned()),
            IntWidth::U64 => ("0".to_owned(), "18446744073709551615".to_owned()),
            IntWidth::I64 => (
                "(- 9223372036854775808)".to_owned(),
                "9223372036854775807".to_owned(),
            ),
            IntWidth::Usize => ("0".to_owned(), ((1u128 << pw) - 1).to_string()),
            IntWidth::Isize => {
                let half = 1u128 << (pw - 1);
                (format!("(- {half})"), (half - 1).to_string())
            }
            IntWidth::MathInt => return None,
        };
        Some(format!("(and (<= {lo} {smt_var}) (<= {smt_var} {hi}))"))
    }

    pub fn range_guard(self, smt_var: &str) -> Option<String> {
        self.range_guard_for_width(smt_var, 64)
    }
}

/// Resolved logical type inside the Typed Logic IR ([`LogicExpr`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogicTy {
    Bool,
    Int(IntWidth),
    Seq(Box<LogicTy>),
    Str,
    Adt(String),
    Unit,
    /// Only produced for genuinely untyped standalone free variables (never for program locals,
    /// literals, or typed quantifier binders).
    Unknown,
}

impl LogicTy {
    pub fn smt_sort(&self) -> &'static str {
        match self {
            LogicTy::Bool => "Bool",
            LogicTy::Seq(_) => "(Seq Int)",
            LogicTy::Str => "String",
            LogicTy::Int(_) | LogicTy::Adt(_) | LogicTy::Unit | LogicTy::Unknown => "Int",
        }
    }

    pub fn range_guard_for_width(&self, smt_var: &str, pointer_width: u32) -> Option<String> {
        match self {
            LogicTy::Int(w) => w.range_guard_for_width(smt_var, pointer_width),
            _ => None,
        }
    }

    pub fn range_guard(&self, smt_var: &str) -> Option<String> {
        self.range_guard_for_width(smt_var, 64)
    }

    fn is_bool_compat(&self) -> bool {
        matches!(self, LogicTy::Bool | LogicTy::Unknown)
    }

    fn is_int_compat(&self) -> bool {
        matches!(self, LogicTy::Int(_) | LogicTy::Unknown)
    }

    fn is_seq_compat(&self) -> bool {
        matches!(self, LogicTy::Seq(_) | LogicTy::Unknown)
    }

    fn is_eq_compat(&self, other: &LogicTy) -> bool {
        if matches!(self, LogicTy::Unknown) || matches!(other, LogicTy::Unknown) {
            return true;
        }
        match (self, other) {
            (LogicTy::Bool, LogicTy::Bool) => true,
            (LogicTy::Int(_), LogicTy::Int(_)) => true,
            (LogicTy::Seq(_), LogicTy::Seq(_)) => true,
            (LogicTy::Str, LogicTy::Str) => true,
            (LogicTy::Unit, LogicTy::Unit) => true,
            (LogicTy::Adt(a), LogicTy::Adt(b)) => a == b,
            // Opaque ADT values are represented as Int identities when compared to Int terms.
            (LogicTy::Adt(_), LogicTy::Int(_)) | (LogicTy::Int(_), LogicTy::Adt(_)) => true,
            _ => false,
        }
    }
}

/// Distinguishes user name/type errors (which MUST fail verification as `Failed`) from
/// genuinely unsupported surface constructs (which report `Unsupported`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExprError {
    NameOrType(String),
    Unsupported(String),
}

impl ExprError {
    pub fn message(&self) -> &str {
        match self {
            ExprError::NameOrType(m) | ExprError::Unsupported(m) => m,
        }
    }

    pub fn into_string(self) -> String {
        match self {
            ExprError::NameOrType(m) | ExprError::Unsupported(m) => m,
        }
    }
}

/// Name-resolved, type-checked, capture-free Typed Logic IR lowered from `FormalExpr`
/// before SMT-LIB emission.
#[derive(Clone, Debug)]
pub enum LogicExpr {
    Bool(bool),
    Int(i64),
    Str(String),
    EmptySeq,
    ListLit(Vec<LogicExpr>),
    /// Bound quantifier variable with a globally unique, collision-free SMT symbol.
    BoundVar {
        sym: String,
        ty: LogicTy,
    },
    /// Resolved program/ghost/model SMT term with its resolved logical type.
    Term {
        smt: String,
        ty: LogicTy,
    },
    Unary {
        op: FormalUnOp,
        expr: Box<LogicExpr>,
        ty: LogicTy,
    },
    Binary {
        op: FormalBinOp,
        lhs: Box<LogicExpr>,
        rhs: Box<LogicExpr>,
        ty: LogicTy,
    },
    If {
        cond: Box<LogicExpr>,
        then_br: Box<LogicExpr>,
        else_br: Box<LogicExpr>,
        ty: LogicTy,
    },
    Quant {
        kind: FormalQuant,
        var_sym: String,
        var_ty: LogicTy,
        body: Box<LogicExpr>,
    },
    SeqLen(Box<LogicExpr>),
    SeqPrefixOf(Box<LogicExpr>, Box<LogicExpr>),
    SeqIndex(Box<LogicExpr>, Box<LogicExpr>),
    SeqSlice {
        base: Box<LogicExpr>,
        start: Box<LogicExpr>,
        end: Option<Box<LogicExpr>>,
    },
}

impl LogicExpr {
    pub fn ty(&self) -> LogicTy {
        match self {
            LogicExpr::Bool(_) | LogicExpr::Quant { .. } | LogicExpr::SeqPrefixOf(_, _) => {
                LogicTy::Bool
            }
            LogicExpr::Int(_) | LogicExpr::SeqLen(_) => LogicTy::Int(IntWidth::MathInt),
            LogicExpr::Str(_) => LogicTy::Str,
            LogicExpr::EmptySeq | LogicExpr::ListLit(_) | LogicExpr::SeqSlice { .. } => {
                LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)))
            }
            LogicExpr::SeqIndex(_, _) => LogicTy::Int(IntWidth::MathInt),
            LogicExpr::BoundVar { ty, .. }
            | LogicExpr::Term { ty, .. }
            | LogicExpr::Unary { ty, .. }
            | LogicExpr::Binary { ty, .. }
            | LogicExpr::If { ty, .. } => ty.clone(),
        }
    }

    /// Emits a sound, capture-free SMT-LIB2 string from a fully resolved & type-checked `LogicExpr`.
    pub fn emit_smt(&self) -> String {
        self.emit_smt_for_width(64)
    }

    /// Emits a sound, capture-free SMT-LIB2 string parameterized by target `pointer_width`.
    pub fn emit_smt_for_width(&self, pointer_width: u32) -> String {
        match self {
            LogicExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            LogicExpr::Int(v) => {
                if *v < 0 {
                    format!("(- {})", v.unsigned_abs())
                } else {
                    v.to_string()
                }
            }
            LogicExpr::Str(s) => format!("\"{}\"", s.replace('"', "\"\"")),
            LogicExpr::EmptySeq => "(as seq.empty (Seq Int))".to_owned(),
            LogicExpr::ListLit(xs) => {
                if xs.is_empty() {
                    "(as seq.empty (Seq Int))".to_owned()
                } else if xs.len() == 1 {
                    format!("(seq.unit {})", xs[0].emit_smt_for_width(pointer_width))
                } else {
                    let parts: Vec<String> = xs
                        .iter()
                        .map(|x| format!("(seq.unit {})", x.emit_smt_for_width(pointer_width)))
                        .collect();
                    format!("(seq.++ {})", parts.join(" "))
                }
            }
            LogicExpr::BoundVar { sym, .. } | LogicExpr::Term { smt: sym, .. } => sym.clone(),
            LogicExpr::Unary { op, expr, .. } => {
                let inner = expr.emit_smt_for_width(pointer_width);
                match op {
                    FormalUnOp::Not => format!("(not {inner})"),
                    FormalUnOp::Neg => format!("(- {inner})"),
                }
            }
            LogicExpr::Binary { op, lhs, rhs, .. } => {
                let l = lhs.emit_smt_for_width(pointer_width);
                let r = rhs.emit_smt_for_width(pointer_width);
                match op {
                    FormalBinOp::Add => format!("(+ {l} {r})"),
                    FormalBinOp::Sub => format!("(- {l} {r})"),
                    FormalBinOp::Mul => format!("(* {l} {r})"),
                    FormalBinOp::Div => smt_trunc_div(&l, &r),
                    FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                    FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
                    FormalBinOp::Eq | FormalBinOp::Iff => format!("(= {l} {r})"),
                    FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                    FormalBinOp::Lt => format!("(< {l} {r})"),
                    FormalBinOp::Le => format!("(<= {l} {r})"),
                    FormalBinOp::Gt => format!("(> {l} {r})"),
                    FormalBinOp::Ge => format!("(>= {l} {r})"),
                    FormalBinOp::And => format!("(and {l} {r})"),
                    FormalBinOp::Or => format!("(or {l} {r})"),
                    FormalBinOp::Implies => format!("(=> {l} {r})"),
                }
            }
            LogicExpr::If {
                cond,
                then_br,
                else_br,
                ..
            } => format!(
                "(ite {} {} {})",
                cond.emit_smt_for_width(pointer_width),
                then_br.emit_smt_for_width(pointer_width),
                else_br.emit_smt_for_width(pointer_width)
            ),
            LogicExpr::Quant {
                kind,
                var_sym,
                var_ty,
                body,
            } => {
                let q = match kind {
                    FormalQuant::Forall => "forall",
                    FormalQuant::Exists => "exists",
                };
                let sort = var_ty.smt_sort();
                let b = body.emit_smt_for_width(pointer_width);
                if let Some(guard) = var_ty.range_guard_for_width(var_sym, pointer_width) {
                    let guarded = match kind {
                        FormalQuant::Forall => format!("(=> {guard} {b})"),
                        FormalQuant::Exists => format!("(and {guard} {b})"),
                    };
                    format!("({q} (({var_sym} Int)) {guarded})")
                } else {
                    format!("({q} (({var_sym} {sort})) {b})")
                }
            }
            LogicExpr::SeqLen(e) => format!("(seq.len {})", e.emit_smt_for_width(pointer_width)),
            LogicExpr::SeqPrefixOf(a, b) => {
                format!(
                    "(seq.prefixof {} {})",
                    a.emit_smt_for_width(pointer_width),
                    b.emit_smt_for_width(pointer_width)
                )
            }
            LogicExpr::SeqIndex(base, idx) => {
                format!(
                    "(seq.nth {} {})",
                    base.emit_smt_for_width(pointer_width),
                    idx.emit_smt_for_width(pointer_width)
                )
            }
            LogicExpr::SeqSlice { base, start, end } => {
                let b = base.emit_smt_for_width(pointer_width);
                let s = start.emit_smt_for_width(pointer_width);
                let len = match end {
                    Some(e) => format!("(- {} {s})", e.emit_smt_for_width(pointer_width)),
                    None => format!("(- (seq.len {b}) {s})"),
                };
                format!("(seq.extract {b} {s} {len})")
            }
        }
    }
}

/// Strictly resolves a surface formal type string against built-in types and module ADTs.
/// Rejects any unknown/unlisted type (e.g., `UnlistedType`) — NEVER silently degrades to `Int`.
pub fn resolve_formal_ty(ty: &str, ir: Option<&IrModule>) -> Result<LogicTy, String> {
    let mut t = ty.trim();
    // Strip trailing borrow/scope annotations (`T^`, `T~`) if written on formal types.
    while t.ends_with('^') || t.ends_with('~') {
        t = t[..t.len() - 1].trim();
    }
    if let Some((base, _)) = t.split_once('@') {
        t = base.trim();
    }
    match t {
        "bool" | "Bool" => return Ok(LogicTy::Bool),
        "u8" => return Ok(LogicTy::Int(IntWidth::U8)),
        "i8" => return Ok(LogicTy::Int(IntWidth::I8)),
        "u16" => return Ok(LogicTy::Int(IntWidth::U16)),
        "i16" => return Ok(LogicTy::Int(IntWidth::I16)),
        "u32" => return Ok(LogicTy::Int(IntWidth::U32)),
        "i32" => return Ok(LogicTy::Int(IntWidth::I32)),
        "u64" => return Ok(LogicTy::Int(IntWidth::U64)),
        "i64" => return Ok(LogicTy::Int(IntWidth::I64)),
        "usize" => return Ok(LogicTy::Int(IntWidth::Usize)),
        "isize" => return Ok(LogicTy::Int(IntWidth::Isize)),
        "int" | "Int" => return Ok(LogicTy::Int(IntWidth::MathInt)),
        "String" | "str" => return Ok(LogicTy::Str),
        "()" | "unit" => return Ok(LogicTy::Unit),
        _ => {}
    }
    if let Some(inner) = t.strip_prefix("Seq<").and_then(|s| s.strip_suffix('>')) {
        let inner_ty = resolve_formal_ty(inner, ir)?;
        return Ok(LogicTy::Seq(Box::new(inner_ty)));
    }
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        let inner_ty = resolve_formal_ty(inner, ir)?;
        return Ok(LogicTy::Seq(Box::new(inner_ty)));
    }
    if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let inner_ty = resolve_formal_ty(inner, ir)?;
        return Ok(LogicTy::Seq(Box::new(inner_ty)));
    }
    if let Some(ir_mod) = ir {
        let short = t.rsplit(['.', ':']).next().unwrap_or(t);
        for idx in 0..ir_mod.tys.adt_count() {
            let adt = ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32));
            let adt_short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
            if adt.name == t || adt_short == short {
                return Ok(LogicTy::Adt(adt.name.clone()));
            }
        }
    }
    Err(format!("unknown formal type `{ty}`"))
}

/// Converts a Body-IR `TyId` to its exact `LogicTy`.
pub(crate) fn logic_ty_from_ir(ir: &IrModule, mut ty: TyId) -> LogicTy {
    for _ in 0..4 {
        match ir.tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Bool) => return LogicTy::Bool,
            Some(TyKind::Int(ity)) => {
                let w = match ity {
                    IntTy::U8 => IntWidth::U8,
                    IntTy::I8 => IntWidth::I8,
                    IntTy::U16 => IntWidth::U16,
                    IntTy::I16 => IntWidth::I16,
                    IntTy::U32 => IntWidth::U32,
                    IntTy::I32 => IntWidth::I32,
                    IntTy::U64 => IntWidth::U64,
                    IntTy::I64 => IntWidth::I64,
                    IntTy::Usize => IntWidth::Usize,
                    IntTy::Isize => IntWidth::Isize,
                };
                return LogicTy::Int(w);
            }
            Some(TyKind::Opaque(OpaqueTy::Vec { element }) | TyKind::Slice(element)) => {
                return LogicTy::Seq(Box::new(logic_ty_from_ir(ir, *element)));
            }
            Some(TyKind::Adt { adt, .. }) => {
                return LogicTy::Adt(ir.tys.adt(*adt).name.clone());
            }
            Some(TyKind::Unit) => return LogicTy::Unit,
            _ => return LogicTy::Unknown,
        }
    }
    LogicTy::Unknown
}

fn infer_smt_term_ty(smt: &str, declared: &BTreeMap<String, String>, env: &SymEnv) -> LogicTy {
    let s = smt.trim();
    if s == "true"
        || s == "false"
        || s.starts_with("(not ")
        || s.starts_with("(and ")
        || s.starts_with("(or ")
        || s.starts_with("(=> ")
        || s.starts_with("(= ")
        || s.starts_with("(< ")
        || s.starts_with("(<= ")
        || s.starts_with("(> ")
        || s.starts_with("(>= ")
        || s.starts_with("(seq.prefixof ")
        || s.starts_with("(forall ")
        || s.starts_with("(exists ")
    {
        return LogicTy::Bool;
    }
    if s.starts_with("(as seq.empty")
        || s.starts_with("(seq.++ ")
        || s.starts_with("(seq.unit ")
        || s.starts_with("(seq.extract ")
        || s.starts_with("mseq_")
    {
        return LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)));
    }
    if s.starts_with("(+ ")
        || s.starts_with("(- ")
        || s.starts_with("(* ")
        || s.starts_with("(div ")
        || s.starts_with("(mod ")
        || s.starts_with("(seq.len ")
        || s.starts_with("(seq.nth ")
        || s.chars().all(|c| c.is_ascii_digit())
    {
        return LogicTy::Int(IntWidth::MathInt);
    }
    if let Some(sort) = declared.get(s).or_else(|| env.declared.get(s)) {
        return match sort.as_str() {
            "Bool" => LogicTy::Bool,
            "(Seq Int)" => LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt))),
            "String" => LogicTy::Str,
            _ => LogicTy::Int(IntWidth::MathInt),
        };
    }
    LogicTy::Unknown
}

/// Maps a ZIL surface formal type name to its SMT-LIB sort (compat helper for standalone tools).
pub fn smt_sort_for_formal_ty(ty: &str) -> &'static str {
    resolve_formal_ty(ty, None)
        .map(|lt| lt.smt_sort())
        .unwrap_or("Int")
}

/// Returns the exact SMT-LIB range predicate for a machine integer type name (`u8`..`isize`)
/// at the requested `pointer_width` (32 or 64).
pub fn int_type_range_guard_for_width(ty: &str, var: &str, pointer_width: u32) -> Option<String> {
    resolve_formal_ty(ty, None)
        .ok()
        .and_then(|lt| lt.range_guard_for_width(var, pointer_width))
}

/// Returns the exact SMT-LIB range predicate for a machine integer type name (`u8`..`isize`).
/// Unbounded mathematical `int`/`Int`, `bool`, and `Seq<...>` return `None`.
pub fn int_type_range_guard(ty: &str, var: &str) -> Option<String> {
    int_type_range_guard_for_width(ty, var, 64)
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

pub(crate) fn field_ty_for_adt_idx(ir: &IrModule, ty: TyId, fi: FieldIdx) -> Option<TyId> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    adt.variants
        .first()
        .and_then(|v| v.fields.get(fi.0 as usize))
        .map(|f| f.ty)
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
        } if args.is_empty() && (method == "seq" || method == "view") => {
            resolve_vec_source_slot(receiver, func, ir)
        }
        FormalExpr::Ident(name) => param_local_by_name(func, name).map(|l| (l, None)),
        FormalExpr::Field { base, name } => {
            if let Some((ploc, None)) = resolve_vec_source_slot(base, func, ir) {
                let pty = func.body.locals[ploc.index()].ty;
                if let Some(fi) = find_adt_field_idx(ir, pty, name) {
                    return Some((ploc, Some(fi)));
                }
            }
            None
        }
        _ => None,
    }
}

/// Collects EVERY distinct `contribution(obj.field)` target inside `expr` (R7: never collapses
/// multiple fields onto a single delta!).
pub(crate) fn collect_all_contribution_targets(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
    out: &mut BTreeSet<(Local, FieldIdx)>,
) {
    match expr {
        FormalExpr::Contribution(inner) => {
            if let Some((loc, Some(fi))) = resolve_vec_source_slot(inner, func, ir) {
                out.insert((loc, fi));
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

/// Computes a bijective, collision-free SMT symbol for an uninterpreted function call
/// `(callee, arity)` using hex encoding (`uf_<hex>_<arity>`). Guaranteed disjoint from
/// `SymEnv` (`v<N>`), quantifier binders (`qv<N>`), field projections (`fp_*`), and every
/// SMT-LIB built-in operator (`not`, `and`, `distinct`, `true`, `false`).
pub(crate) fn isolated_uf_sym(callee: &str, arity: usize) -> String {
    let mut out = String::with_capacity(callee.len() * 2 + 12);
    out.push_str("uf_");
    for b in callee.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    use std::fmt::Write;
    let _ = write!(&mut out, "_{arity}");
    out
}

/// Unified typed formal expression resolver & emitter bound to a live program-point `SymEnv`,
/// entry snapshot `entry`, optional `IrModule` / `Function` for exact type checking, pure
/// helper inlining, and per-place `contribution(...)` deltas, plus optional extra bindings
/// (protocol params, ghost variables, `after` callback args/ret, `#spec` `let` bindings, `result`).
pub(crate) struct FormalEvalCtx<'a> {
    pub cur: &'a SymEnv,
    pub entry: &'a SymEnv,
    pub func: Option<&'a Function>,
    pub ir: Option<&'a IrModule>,
    pub extra: &'a BTreeMap<String, String>,
    pub contrib_deltas: Option<&'a BTreeMap<(Local, FieldIdx), String>>,
    pub declared: &'a mut BTreeMap<String, String>,
    /// Lexical map `surface_var_name -> (unique_capture_free_smt_sym, resolved_logic_ty)`.
    pub bound_vars: BTreeMap<String, (String, LogicTy)>,
    pub qvar_counter: usize,
    pub allow_standalone_idents: bool,
    pub allow_uninterpreted_calls: bool,
}

impl<'a> FormalEvalCtx<'a> {
    /// Allocates a globally collision-free quantifier binder symbol (`qv0`, `qv1`, ...)
    /// guaranteed disjoint from every declared constant, `cur`/`entry` environment symbol,
    /// and `extra` binding value.
    fn alloc_qvar_sym(&mut self) -> String {
        loop {
            let qid = self.qvar_counter;
            self.qvar_counter += 1;
            let cand = format!("qv{qid}");
            if !self.declared.contains_key(&cand)
                && !self.cur.declared.contains_key(&cand)
                && !self.entry.declared.contains_key(&cand)
                && !self.bound_vars.values().any(|(s, _)| s == &cand)
                && !self.extra.values().any(|v| v == &cand)
            {
                return cand;
            }
        }
    }

    /// Computes a deterministic, strictly injective SMT symbol for projecting
    /// `field_name` off a non-local expression `base_smt`. Hex-encoding both strings
    /// guarantees injectivity across arbitrary S-expressions (`(+ v0 1)` vs `(- v0 1)`),
    /// and because program locals/fields live in `v0, v1, ...`, `fp_*` never collides
    /// with any user parameter or local regardless of identifier spelling.
    fn injective_field_proj_sym(base_smt: &str, field_name: &str) -> String {
        fn hex_encode(s: &str) -> String {
            let mut out = String::with_capacity(s.len() * 2);
            for b in s.as_bytes() {
                use std::fmt::Write;
                let _ = write!(&mut out, "{b:02x}");
            }
            out
        }
        format!("fp_{}__{}", hex_encode(base_smt), hex_encode(field_name))
    }

    fn smt_mentions_bound_qvar(&self, smt: &str) -> bool {
        self.bound_vars.values().any(|(qsym, _)| {
            smt == qsym
                || smt
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|tok| tok == qsym)
        })
    }

    /// Lowers `expr` into the Typed Logic IR ([`LogicExpr`]) and emits capture-free SMT-LIB.
    pub fn lower_and_emit(&mut self, expr: &FormalExpr) -> Result<String, ExprError> {
        let logic = self.lower_inner(expr, false)?;
        Ok(logic.emit_smt_for_width(self.cur.pointer_width))
    }

    pub fn eval(&mut self, expr: &FormalExpr) -> Result<String, String> {
        self.lower_and_emit(expr).map_err(ExprError::into_string)
    }

    fn lower_inner(&mut self, expr: &FormalExpr, use_entry: bool) -> Result<LogicExpr, ExprError> {
        let env = if use_entry { self.entry } else { self.cur };
        match expr {
            FormalExpr::Bool(b) => Ok(LogicExpr::Bool(*b)),
            FormalExpr::Int(v) => Ok(LogicExpr::Int(*v)),
            FormalExpr::Str(s) => Ok(LogicExpr::Str(s.clone())),
            FormalExpr::EmptySeq => Ok(LogicExpr::EmptySeq),
            FormalExpr::ListLit(xs) => {
                let mut items = Vec::with_capacity(xs.len());
                for x in xs {
                    items.push(self.lower_inner(x, use_entry)?);
                }
                Ok(LogicExpr::ListLit(items))
            }
            FormalExpr::Ident(name) => {
                // 1. Lexically bound quantifier variables ALWAYS shadow locals/fields/ghosts,
                //    using their globally unique capture-free SMT symbol (`qv<id>`).
                if let Some((sym, ty)) = self.bound_vars.get(name) {
                    return Ok(LogicExpr::BoundVar {
                        sym: sym.clone(),
                        ty: ty.clone(),
                    });
                }
                // 2. Explicit extra bindings (protocol params, ghost vars, `after` args/ret,
                //    `result` in postconditions, `cancelled`/`inactive`/`rejected`, `let` bindings).
                if !use_entry && let Some(v) = self.extra.get(name) {
                    let ty = self.infer_extra_ty(name, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // 3. Real Body-IR local / parameter of `func`!
                if let Some(&loc) = env.name_to_local.get(name) {
                    let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                    let ty = self.local_logic_ty(root);
                    if let Some(v) = env.local_expr.get(&loc) {
                        return Ok(LogicExpr::Term { smt: v.clone(), ty });
                    }
                    if let Some(v) = env.local_expr.get(&root) {
                        return Ok(LogicExpr::Term { smt: v.clone(), ty });
                    }
                }
                // 4. Fallback to `extra` inside `old(...)` for entry-bound snapshots/params.
                if let Some(v) = self.extra.get(name) {
                    let ty = self.infer_extra_ty(name, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // 5. Truly standalone mode ONLY (`eval_standalone_formal_expr`, no function scope).
                //    Never emit a symbol colliding with an active quantifier binder (`qv<N>`).
                if self.allow_standalone_idents {
                    if name == "result" {
                        self.declared
                            .entry("result".to_owned())
                            .or_insert_with(|| "Int".to_owned());
                        return Ok(LogicExpr::Term {
                            smt: "result".to_owned(),
                            ty: LogicTy::Unknown,
                        });
                    }
                    let collides_qvar = self.bound_vars.values().any(|(s, _)| s == name)
                        || (name.starts_with("qv")
                            && name.len() > 2
                            && name[2..].bytes().all(|b| b.is_ascii_digit()));
                    let smt = if collides_qvar {
                        Self::injective_field_proj_sym("standalone", name)
                    } else {
                        name.clone()
                    };
                    self.declared
                        .entry(smt.clone())
                        .or_insert_with(|| "Int".to_owned());
                    return Ok(LogicExpr::Term {
                        smt,
                        ty: LogicTy::Unknown,
                    });
                }
                // 6. FAIL-CLOSED: Reject unresolved identifiers (fixes `#assert missing == missing`)!
                let scope = self.func.map(|f| f.name.as_str()).unwrap_or("protocol");
                Err(ExprError::NameOrType(format!(
                    "unresolved identifier `{name}` in formal expression for `{scope}`"
                )))
            }
            FormalExpr::Deref(inner) => self.lower_inner(inner, use_entry),
            FormalExpr::Old(inner) => self.lower_inner(inner, true),
            FormalExpr::Final(inner) => {
                let lowered = self.lower_inner(inner, use_entry)?;
                let ty = lowered.ty();
                let s = lowered.emit_smt_for_width(self.cur.pointer_width);
                Ok(LogicExpr::Term {
                    smt: format!("final_{}", sanitize_smt_ident(&s)),
                    ty,
                })
            }
            FormalExpr::Contribution(inner) => {
                // R7: Resolve EACH `contribution(obj.field)` to its OWN `(Local, FieldIdx)` delta!
                if let (Some(deltas), Some(func), Some(ir)) =
                    (self.contrib_deltas, self.func, self.ir)
                {
                    let Some((cloc, Some(cfi))) = resolve_vec_source_slot(inner, func, ir) else {
                        return Err(ExprError::NameOrType(format!(
                            "cannot resolve `contribution(...)` target `{inner:?}` to a struct field in `{}`",
                            func.name
                        )));
                    };
                    let Some(delta_smt) = deltas.get(&(cloc, cfi)) else {
                        return Err(ExprError::NameOrType(format!(
                            "missing arithmetic delta for `contribution(...)` target ({cloc:?}, {cfi:?}) in `{}`",
                            func.name
                        )));
                    };
                    return Ok(LogicExpr::Term {
                        smt: delta_smt.clone(),
                        ty: LogicTy::Int(IntWidth::I64),
                    });
                }
                let inner_s = self
                    .lower_inner(inner, use_entry)?
                    .emit_smt_for_width(self.cur.pointer_width);
                let sym = format!("contrib_{}", sanitize_smt_ident(&inner_s));
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(LogicExpr::Term {
                    smt: sym,
                    ty: LogicTy::Int(IntWidth::MathInt),
                })
            }
            FormalExpr::Field { base, name } => {
                if let Some((field_val, field_ty)) =
                    self.resolve_field_smt_and_ty(base, name, use_entry)
                {
                    return Ok(LogicExpr::Term {
                        smt: field_val,
                        ty: field_ty,
                    });
                }
                // Check `extra` for dotted key (e.g. `req.gen` or `catalog.items`).
                if let Some(path) = formal_field_path(expr)
                    && let Some(v) = self.extra.get(&path)
                {
                    let ty = self.infer_extra_ty(&path, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // If `base` resolves to a known Body-IR local with a known ADT, a missing field
                // is a definite name/type error (NEVER fabricate `obj_bogus : Int`!).
                if let Some(base_ident) = root_ident_of(base)
                    && let Some(&loc) = env.name_to_local.get(base_ident)
                {
                    let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                    if env.local_adt.contains_key(&root) {
                        return Err(ExprError::NameOrType(format!(
                            "unknown field `{name}` on `{base_ident}` in formal expression"
                        )));
                    }
                }
                // Allow protocol/model param field projection (`req.gen`) ONLY if `base` itself resolves!
                let base_logic = self.lower_inner(base, use_entry)?;
                let b = base_logic.emit_smt_for_width(self.cur.pointer_width);
                if matches!(base_logic, LogicExpr::BoundVar { .. })
                    || self.smt_mentions_bound_qvar(&b)
                {
                    // Validate unknown fields on quantified ADT first for clear diagnostics.
                    if let LogicTy::Adt(adt_name) = base_logic.ty()
                        && let Some(ir) = self.ir
                    {
                        let exists = (0..ir.tys.adt_count())
                            .map(|idx| ir.tys.adt(zil_ir::body::AdtId(idx as u32)))
                            .find(|a| a.name == adt_name)
                            .and_then(|a| a.variants.first())
                            .is_some_and(|v| v.fields.iter().any(|f| f.name == *name));
                        if !exists {
                            return Err(ExprError::NameOrType(format!(
                                "unknown field `{name}` on quantified `{adt_name}`"
                            )));
                        }
                    }
                    // Fail closed instead of emitting an unsound top-level free constant for a
                    // field projection depending on a quantifier-bound variable.
                    return Err(ExprError::Unsupported(format!(
                        "field projection `.{name}` on quantifier-bound expression `{b}` is not yet supported"
                    )));
                }
                let sym = Self::injective_field_proj_sym(&b, name);
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(LogicExpr::Term {
                    smt: sym,
                    ty: LogicTy::Unknown,
                })
            }
            FormalExpr::Unary { op, expr } => {
                let inner = self.lower_inner(expr, use_entry)?;
                let ty = match op {
                    FormalUnOp::Not => {
                        if !inner.ty().is_bool_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: logical `!` requires `bool`, got `{:?}`",
                                inner.ty()
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalUnOp::Neg => {
                        if !inner.ty().is_int_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: unary `-` requires integer, got `{:?}`",
                                inner.ty()
                            )));
                        }
                        LogicTy::Int(IntWidth::MathInt)
                    }
                };
                Ok(LogicExpr::Unary {
                    op: *op,
                    expr: Box::new(inner),
                    ty,
                })
            }
            FormalExpr::Binary { op, lhs, rhs } => {
                let l = self.lower_inner(lhs, use_entry)?;
                let r = self.lower_inner(rhs, use_entry)?;
                let lt = l.ty();
                let rt = r.ty();
                let res_ty = match op {
                    FormalBinOp::Add
                    | FormalBinOp::Sub
                    | FormalBinOp::Mul
                    | FormalBinOp::Div
                    | FormalBinOp::Mod => {
                        if !lt.is_int_compat() || !rt.is_int_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in arithmetic `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Int(IntWidth::MathInt)
                    }
                    FormalBinOp::Lt | FormalBinOp::Le | FormalBinOp::Gt | FormalBinOp::Ge => {
                        if !lt.is_int_compat() || !rt.is_int_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in comparison `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalBinOp::And
                    | FormalBinOp::Or
                    | FormalBinOp::Implies
                    | FormalBinOp::Iff => {
                        if !lt.is_bool_compat() || !rt.is_bool_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in boolean `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalBinOp::Concat => {
                        if !lt.is_seq_compat() || !rt.is_seq_compat() {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in `++`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)))
                    }
                    FormalBinOp::Eq | FormalBinOp::Ne => {
                        if !lt.is_eq_compat(&rt) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in equality `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                };
                Ok(LogicExpr::Binary {
                    op: *op,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                    ty: res_ty,
                })
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                let c = self.lower_inner(cond, use_entry)?;
                if !c.ty().is_bool_compat() {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: `if` condition must be `bool`, got `{:?}`",
                        c.ty()
                    )));
                }
                let t = self.lower_inner(then_br, use_entry)?;
                let e = self.lower_inner(else_br, use_entry)?;
                if !t.ty().is_eq_compat(&e.ty()) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch between `if` branches: `{:?}` vs `{:?}`",
                        t.ty(),
                        e.ty()
                    )));
                }
                let ty = if matches!(t.ty(), LogicTy::Unknown) {
                    e.ty()
                } else {
                    t.ty()
                };
                Ok(LogicExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(t),
                    else_br: Box::new(e),
                    ty,
                })
            }
            FormalExpr::Index { base, index } => {
                let b = self.lower_inner(base, use_entry)?;
                let i = self.lower_inner(index, use_entry)?;
                if !b.ty().is_seq_compat() {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: index base must be `Seq`, got `{:?}`",
                        b.ty()
                    )));
                }
                if !i.ty().is_int_compat() {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: index must be integer, got `{:?}`",
                        i.ty()
                    )));
                }
                Ok(LogicExpr::SeqIndex(Box::new(b), Box::new(i)))
            }
            FormalExpr::Slice { base, start, end } => {
                let b = self.lower_inner(base, use_entry)?;
                let s = match start {
                    Some(x) => self.lower_inner(x, use_entry)?,
                    None => LogicExpr::Int(0),
                };
                let e = match end {
                    Some(x) => Some(Box::new(self.lower_inner(x, use_entry)?)),
                    None => None,
                };
                Ok(LogicExpr::SeqSlice {
                    base: Box::new(b),
                    start: Box::new(s),
                    end: e,
                })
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
                    return Ok(LogicExpr::EmptySeq);
                }
                match method.as_str() {
                    "seq" | "view" if args.is_empty() => {
                        let r = self.lower_inner(receiver, use_entry)?;
                        let smt = r.emit_smt_for_width(self.cur.pointer_width);
                        Ok(LogicExpr::Term {
                            smt,
                            ty: LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt))),
                        })
                    }
                    "len" if args.is_empty() => {
                        let r = self.lower_inner(receiver, use_entry)?;
                        Ok(LogicExpr::SeqLen(Box::new(r)))
                    }
                    "is_prefix_of" if args.len() == 1 => {
                        let r = self.lower_inner(receiver, use_entry)?;
                        let a = self.lower_inner(&args[0], use_entry)?;
                        Ok(LogicExpr::SeqPrefixOf(Box::new(r), Box::new(a)))
                    }
                    _ => {
                        if let Some((inlined, ret_ty)) =
                            self.try_inline_pure_method(receiver, method, args, use_entry)?
                        {
                            return Ok(LogicExpr::Term {
                                smt: inlined,
                                ty: ret_ty,
                            });
                        }
                        Err(ExprError::Unsupported(format!(
                            "unsupported method call `.{method}(...)` in typed formal expression lowering"
                        )))
                    }
                }
            }
            FormalExpr::Call { callee, args } => {
                if callee == "empty" && args.is_empty() {
                    return Ok(LogicExpr::EmptySeq);
                }
                if let Some(ir) = self.ir
                    && let Some((inlined, ret_ty)) =
                        self.try_inline_pure_free_fn(ir, callee, args, use_entry)?
                {
                    return Ok(LogicExpr::Term {
                        smt: inlined,
                        ty: ret_ty,
                    });
                }
                if args.is_empty() {
                    if let Some(v) = self.extra.get(callee) {
                        let ty = self.infer_extra_ty(callee, v, env);
                        return Ok(LogicExpr::Term { smt: v.clone(), ty });
                    }
                    if self.allow_standalone_idents || self.allow_uninterpreted_calls {
                        let uf = isolated_uf_sym(callee, 0);
                        self.declared
                            .entry(uf.clone())
                            .or_insert_with(|| "Int".to_owned());
                        return Ok(LogicExpr::Term {
                            smt: uf,
                            ty: LogicTy::Unknown,
                        });
                    }
                    return Err(ExprError::NameOrType(format!(
                        "unresolved zero-arg call `{callee}()` in formal expression"
                    )));
                }
                if self.allow_standalone_idents || self.allow_uninterpreted_calls {
                    let uf = isolated_uf_sym(callee, args.len());
                    let mut rendered = Vec::with_capacity(args.len());
                    for a in args {
                        rendered.push(
                            self.lower_inner(a, use_entry)?
                                .emit_smt_for_width(self.cur.pointer_width),
                        );
                    }
                    return Ok(LogicExpr::Term {
                        smt: format!("({uf} {})", rendered.join(" ")),
                        ty: LogicTy::Unknown,
                    });
                }
                Err(ExprError::Unsupported(format!(
                    "unresolved or non-pure function call `{callee}(...)` in typed formal expression lowering"
                )))
            }
            FormalExpr::Quant {
                kind,
                var,
                ty,
                body,
            } => {
                // Strict type resolution (REJECTS `UnlistedType`!)
                let var_ty = resolve_formal_ty(ty, self.ir).map_err(ExprError::NameOrType)?;
                // Capture-avoiding globally fresh SMT binder (`qv<id>`) guaranteed disjoint
                // from every program symbol (`v0, v1, ...`) and declared constant!
                let var_sym = self.alloc_qvar_sym();
                let prev = self
                    .bound_vars
                    .insert(var.clone(), (var_sym.clone(), var_ty.clone()));
                let body_res = self.lower_inner(body, use_entry);
                match prev {
                    Some(old_b) => {
                        self.bound_vars.insert(var.clone(), old_b);
                    }
                    None => {
                        self.bound_vars.remove(var);
                    }
                }
                let body_logic = body_res?;
                if !body_logic.ty().is_bool_compat() {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: quantifier body must be `bool`, got `{:?}`",
                        body_logic.ty()
                    )));
                }
                Ok(LogicExpr::Quant {
                    kind: *kind,
                    var_sym,
                    var_ty,
                    body: Box::new(body_logic),
                })
            }
            FormalExpr::Lambda { .. } => Err(ExprError::Unsupported(
                "lambda expression cannot be directly lowered to an SMT term".to_owned(),
            )),
        }
    }

    fn local_logic_ty(&self, loc: Local) -> LogicTy {
        if let (Some(func), Some(ir)) = (self.func, self.ir)
            && let Some(ld) = func.body.locals.get(loc.index())
        {
            return logic_ty_from_ir(ir, ld.ty);
        }
        if self.cur.local_is_bool.contains(&loc) {
            return LogicTy::Bool;
        }
        if self.cur.local_is_seq.contains(&loc) {
            return LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)));
        }
        LogicTy::Int(IntWidth::MathInt)
    }

    fn infer_extra_ty(&self, name: &str, smt: &str, env: &SymEnv) -> LogicTy {
        if name == "result"
            && let (Some(func), Some(ir)) = (self.func, self.ir)
        {
            return logic_ty_from_ir(ir, func.sig.result);
        }
        infer_smt_term_ty(smt, self.declared, env)
    }

    fn resolve_field_smt_and_ty(
        &self,
        base: &FormalExpr,
        field: &str,
        use_entry: bool,
    ) -> Option<(String, LogicTy)> {
        let env = if use_entry { self.entry } else { self.cur };
        match base {
            FormalExpr::Ident(base_name) => {
                // Bound quantifier variables shadow outer program locals with the same name!
                if self.bound_vars.contains_key(base_name) {
                    return None;
                }
                let &loc = env.name_to_local.get(base_name)?;
                let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                let &fi = env.adt_field_names.get(&(root, field.to_owned()))?;
                let smt = env.field_expr.get(&(root, fi))?.clone();
                let ty = if let (Some(func), Some(ir)) = (self.func, self.ir)
                    && let Some(ld) = func.body.locals.get(root.index())
                    && let Some(fty) = field_ty_for_adt_idx(ir, ld.ty, fi)
                {
                    logic_ty_from_ir(ir, fty)
                } else {
                    infer_smt_term_ty(&smt, self.declared, env)
                };
                Some((smt, ty))
            }
            FormalExpr::Deref(inner) => self.resolve_field_smt_and_ty(inner, field, use_entry),
            FormalExpr::Old(inner) => self.resolve_field_smt_and_ty(inner, field, true),
            _ => None,
        }
    }

    fn try_inline_pure_method(
        &mut self,
        receiver: &FormalExpr,
        method: &str,
        args: &[FormalExpr],
        use_entry: bool,
    ) -> Result<Option<(String, LogicTy)>, ExprError> {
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
        if self.bound_vars.contains_key(recv_name) {
            return Ok(None);
        }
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
            arg_smts.push(
                self.lower_inner(a, use_entry)?
                    .emit_smt_for_width(self.cur.pointer_width),
            );
        }
        let ret_ty = logic_ty_from_ir(ir, callee_fn.sig.result);
        Ok(
            inline_pure_method_on_receiver(ir, callee_fn, env, root_loc, &arg_smts, self.declared)
                .map(|s| (s, ret_ty)),
        )
    }

    fn try_inline_pure_free_fn(
        &mut self,
        ir: &IrModule,
        callee: &str,
        args: &[FormalExpr],
        use_entry: bool,
    ) -> Result<Option<(String, LogicTy)>, ExprError> {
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
            arg_smts.push(
                self.lower_inner(a, use_entry)?
                    .emit_smt_for_width(self.cur.pointer_width),
            );
        }
        let ret_ty = logic_ty_from_ir(ir, callee_fn.sig.result);
        Ok(inline_pure_fn_with_args_for_width(
            ir,
            callee_fn,
            &arg_smts,
            None,
            self.cur.pointer_width,
            self.declared,
        )
        .map(|s| (s, ret_ty)))
    }
}

fn root_ident_of(e: &FormalExpr) -> Option<&str> {
    match e {
        FormalExpr::Ident(s) => Some(s.as_str()),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => root_ident_of(inner),
        _ => None,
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

/// Standalone fail-closed SMT expression encoder (used by `smt.rs`, `kernel.rs`, and
/// `unsafe_drop.rs`). Enforces strict type resolution (`resolve_formal_ty`), capture-avoiding
/// quantifier binders (`__qvar_N_x`), and machine integer range guards.
pub fn eval_standalone_formal_expr(expr: &FormalExpr) -> Result<String, String> {
    eval_standalone_formal_expr_for_width(expr, 64)
}

/// Standalone fail-closed SMT expression encoder parameterized by target `pointer_width`.
pub fn eval_standalone_formal_expr_for_width(
    expr: &FormalExpr,
    pointer_width: u32,
) -> Result<String, String> {
    let empty_env = SymEnv {
        pointer_width: crate::reuse::normalize_pointer_width(pointer_width),
        ..SymEnv::default()
    };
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
        bound_vars: BTreeMap::new(),
        qvar_counter: 0,
        allow_standalone_idents: true,
        allow_uninterpreted_calls: true,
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
    let mut cenv = SymEnv::from_function_with_width(callee_fn, ir, caller_env.pointer_width);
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
pub(crate) fn inline_pure_fn_with_args_for_width(
    ir: &IrModule,
    callee_fn: &Function,
    arg_smts: &[String],
    elem_param_prefix: Option<&str>,
    pointer_width: u32,
    out_declared: &mut BTreeMap<String, String>,
) -> Option<String> {
    let mut cenv = SymEnv::from_function_with_width(callee_fn, ir, pointer_width);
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
        match &inst.kind {
            InstructionKind::Assign { dest, value } => {
                // Pure helpers must not mutate fields, projections, or closure captures.
                if dest.as_local().is_none() {
                    visiting.remove(&bi);
                    return None;
                }
                env.step_assign(dest, value);
            }
            InstructionKind::Replace { .. } | InstructionKind::Swap { .. } => {
                visiting.remove(&bi);
                return None;
            }
            _ => {}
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

    #[test]
    fn r6_p0_2_typed_logic_ir_isolates_quantifier_capture_and_rejects_unresolved() {
        // 1. Unknown type `UnlistedType` MUST be rejected!
        let bad_ty = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "UnlistedType".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                rhs: Box::new(FormalExpr::Ident("x".to_owned())),
            }),
        };
        assert!(
            eval_standalone_formal_expr(&bad_ty).is_err(),
            "UnlistedType MUST be rejected by resolve_formal_ty!"
        );

        // 2. Capture avoidance: `result == x` inside `forall x: i64` when outer `result` is `x`
        //    MUST bind quantifier `x` to `__qvar_0_x` (distinct from program param `x`)!
        let env = SymEnv::default();
        let mut extra = BTreeMap::new();
        extra.insert("result".to_owned(), "x".to_owned());
        let mut decls = BTreeMap::new();
        decls.insert("x".to_owned(), "Int".to_owned());
        let mut ctx = FormalEvalCtx {
            cur: &env,
            entry: &env,
            func: None,
            ir: None,
            extra: &extra,
            contrib_deltas: None,
            declared: &mut decls,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let capture_expr = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "i64".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Ident("x".to_owned())),
            }),
        };
        let smt = ctx.eval(&capture_expr).expect("encode capture test");
        assert!(
            smt.contains("qv0") && smt.contains("(= x qv0)"),
            "quantifier binder MUST NOT capture outer `x`, got: {smt}"
        );
        let vc = SmtVc {
            name: "p0_2_no_capture".to_owned(),
            logic: "ALL".to_owned(),
            declarations: vec!["(declare-const x Int)".to_owned()],
            hypotheses: vec!["true".to_owned()],
            conclusion: smt,
            allow_vacuous: false,
        };
        assert!(
            !check_vc(&vc, SmtSolver::Z3, false).is_proved(false),
            "`forall x: i64, result == x` with `result == x` MUST be refuted!"
        );

        // 2b. Quantifier collision resistance when outer param is literally named `__qvar_0_k` or `qv0`.
        let mut extra_q = BTreeMap::new();
        extra_q.insert("result".to_owned(), "qv0".to_owned());
        let mut decls_q = BTreeMap::new();
        decls_q.insert("qv0".to_owned(), "Int".to_owned());
        let mut ctx_q = FormalEvalCtx {
            cur: &env,
            entry: &env,
            func: None,
            ir: None,
            extra: &extra_q,
            contrib_deltas: None,
            declared: &mut decls_q,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let collide_expr = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "k".to_owned(),
            ty: "i64".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Ident("k".to_owned())),
            }),
        };
        let smt_q = ctx_q.eval(&collide_expr).expect("encode collide test");
        assert!(
            smt_q.contains("qv1") && smt_q.contains("(= qv0 qv1)"),
            "quantifier binder MUST skip colliding `qv0` and bind `qv1`, got: {smt_q}"
        );

        // 3. Unresolved identifier `missing == missing` MUST be rejected when `allow_standalone_idents == false`!
        let missing_expr = FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: Box::new(FormalExpr::Ident("missing".to_owned())),
            rhs: Box::new(FormalExpr::Ident("missing".to_owned())),
        };
        assert!(
            matches!(
                ctx.lower_and_emit(&missing_expr),
                Err(ExprError::NameOrType(_))
            ),
            "unresolved `missing == missing` MUST be rejected with NameOrType!"
        );
    }

    #[test]
    fn pure_inliner_rejects_replace_swap_and_capture_matching_slice() {
        use zil_base::{FileId, Span};
        use zil_ir::body::{
            Block, Body, ConstValue, FnRole, FnSig, Instruction, LocalDecl, Operand, ParamEnv,
            Place, PlaceRoot, ResumeMode, Rvalue, TyTable,
        };

        let sp = Span::new(FileId(0), 0, 0);
        let mut tys = TyTable::new();
        let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));

        let make_fn = |inst: InstructionKind| Function {
            name: "mut_helper".to_owned(),
            sig: FnSig {
                params: vec![ty_i64],
                result: ty_i64,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("x".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("old".to_owned()),
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: ty_i64,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![Block {
                    instructions: vec![Instruction {
                        kind: inst,
                        span: sp,
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(0))),
                    },
                    terminator_span: sp,
                }],
            },
        };

        let ir = IrModule {
            tys,
            functions: Vec::new(),
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };

        let fn_replace = make_fn(InstructionKind::Replace {
            place: Place::local(Local(0)),
            value: Operand::Const(ConstValue::Int {
                ty: IntTy::I64,
                bits: 99,
            }),
            old: Local(1),
        });
        let fn_swap = make_fn(InstructionKind::Swap {
            left: Place::local(Local(0)),
            right: Place::local(Local(1)),
        });
        let fn_capture = make_fn(InstructionKind::Assign {
            dest: Place {
                root: PlaceRoot::Capture(0),
                projections: Vec::new(),
            },
            value: Rvalue::Use(Operand::Const(ConstValue::Int {
                ty: IntTy::I64,
                bits: 1,
            })),
        });

        let args = vec!["arg0".to_owned()];
        for (label, f) in [
            ("Replace", &fn_replace),
            ("Swap", &fn_swap),
            ("Capture", &fn_capture),
        ] {
            assert!(
                !crate::reuse::is_pure_inlinable_ir_fn(f),
                "{label} must disqualify is_pure_inlinable_ir_fn"
            );
            let mut decls = BTreeMap::new();
            assert!(
                inline_pure_fn_with_args_for_width(&ir, f, &args, None, 64, &mut decls).is_none(),
                "{label} must be rejected by eval_pure_ir_block"
            );
        }
    }
}
